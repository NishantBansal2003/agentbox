//! Persist Gondolin launch plans and manage detached VM workers.

use super::{
    Background, GondolinError, Request, checked_state_path, ensure_private_directory, lock_path,
    mount_path, persistent_disk, resolve, run,
};
use crate::agent::Agent;
use crate::commands::{CHECK_AUTH_COMMAND, CommandError};
use crate::config::{Config, WorkspaceMode};
use crate::runner::{LogEvent, SUPERVISE_COMMAND, SessionMode};
use crate::sandbox::{SUBSCRIPTION_ENV, check_tree};
use clap::Args;
use rustix::fs::{Mode, OFlags, open, openat};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(50);
const START_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(20);

/// Internal command that holds the VM and disk locks for one invocation.
#[derive(Args, Debug)]
pub struct VmWorkerArgs {
    state: PathBuf,
}

#[derive(Serialize)]
struct Status {
    phase: &'static str,
    exit_code: Option<u8>,
    activity: Option<String>,
    retry_at: Option<u64>,
    blocker: Option<String>,
}

/// Prepare the task's launch plan and start a detached VM.
///
/// # Errors
/// Reports invalid VM settings, insecure mounts and worker startup failures.
pub fn start(config: &Config) -> Result<(), CommandError> {
    if config.limits.swap_gib.is_some_and(|swap| swap != 0) || config.limits.pids.is_some() {
        return Err(GondolinError::UnsupportedSettings.into());
    }
    let assets = config
        .gondolin
        .as_ref()
        .ok_or_else(|| error("set [gondolin] sdk and image in run.toml"))?;
    let sdk = resolve(&assets.sdk, "SDK", false)?;
    let image = resolve(&assets.image, "image", true)?;
    let project = config
        .workspace
        .directory
        .as_deref()
        .map(|path| mount_path(path, "workspace"))
        .transpose()?;
    let references = config
        .workspace
        .references
        .iter()
        .map(|reference| {
            Ok((
                reference.name.clone(),
                mount_path(&reference.directory, "reference")?,
            ))
        })
        .collect::<Result<Vec<_>, CommandError>>()?;
    let state = checked_state_path(config, &image, project.as_deref(), &references)?;
    ensure_private_directory(&state)?;
    let state = state.join("run");
    ensure_private_directory(&state)?;
    let _transition = lock_path(&state.join("transition.lock"))?;
    if active(&state)? {
        return Err(error("task already has a running VM").into());
    }
    if state.join("launch.json").exists() {
        return Err(error("task already has a retained run; use resume").into());
    }
    let (disk, disk_lock) = persistent_disk(
        config,
        &image,
        project.as_deref(),
        &references,
        Some(config.agent.name()),
    )?;
    let control = state.join("control");
    ensure_private_directory(&control)?;
    fs::copy(
        env::current_exe().map_err(GondolinError::State)?,
        control.join("agentbox"),
    )
    .map_err(GondolinError::State)?;
    fs::copy(&config.prompt, control.join("PROMPT.md")).map_err(GondolinError::State)?;
    fs::create_dir_all(&config.output_dir).map_err(GondolinError::State)?;
    check_tree(&config.output_dir)?;
    let (source, checkout) = match config.workspace.mode {
        WorkspaceMode::Copy => (project, None),
        WorkspaceMode::Host => (None, project),
    };
    let request = Request {
        sdk,
        image,
        command: supervisor_args(config),
        output: Some(config.output_dir.clone()),
        source,
        checkout,
        disk: Some(disk),
        references,
        memory_gib: config.limits.memory_gib.map(std::num::NonZeroU16::get),
        cpus: config.limits.cpus.map(std::num::NonZeroU16::get),
        login_environment: None,
        background: Some(Background {
            state: state.clone(),
            control,
            model: config.model.clone(),
            effort: config.effort.clone(),
            nested_kvm: config.devices.kvm,
            kernel_args: assets.kernel_args.clone(),
        }),
    };
    write_json(&state.join("launch.json"), &request)?;
    register(config.canonical_task_dir())?;
    drop(disk_lock);
    spawn_worker(&state, false)?;
    Ok(())
}

/// Read the trusted host registry for the dashboard.
///
/// # Errors
/// Reports unavailable registry metadata or an invalid record.
pub fn registered_tasks() -> Result<Vec<PathBuf>, GondolinError> {
    let entries = match fs::read_dir(registry()?) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(GondolinError::State(err)),
    };
    let mut tasks = Vec::new();
    for entry in entries {
        let entry = entry.map_err(GondolinError::State)?;
        if entry.path().extension().is_some_and(|ext| ext == "json")
            && entry.file_type().map_err(GondolinError::State)?.is_file()
        {
            let bytes = fs::read(entry.path()).map_err(GondolinError::State)?;
            let task: PathBuf = serde_json::from_slice(&bytes).map_err(GondolinError::Request)?;
            if task.join(".agentbox-gondolin/run/launch.json").is_file() {
                tasks.push(task);
            }
        }
    }
    tasks.sort();
    Ok(tasks)
}

/// Resume a retained VM with its original launch plan.
///
/// # Errors
/// Reports unavailable state and runs that are active or complete.
pub fn resume(task: &Path) -> Result<(), CommandError> {
    let state = state_for(task)?;
    let _transition = lock_path(&state.join("transition.lock"))?;
    let request = plan(&state)?;
    if active(&state)? || artifact(request.output.as_deref(), "DONE")?.is_some() {
        return Err(error("only an unfinished, stopped VM can be resumed").into());
    }
    spawn_worker(&state, true)?;
    Ok(())
}

/// Request cancellation and wait for the VM to close.
///
/// # Errors
/// Reports missing state or a VM that fails to stop within the deadline.
pub fn stop(task: &Path) -> Result<(), CommandError> {
    let state = state_for(task)?;
    let _transition = lock_path(&state.join("transition.lock"))?;
    plan(&state)?;
    if !active(&state)? {
        return Ok(());
    }
    fs::write(state.join("stop"), []).map_err(GondolinError::State)?;
    let started = Instant::now();
    while active(&state)? {
        if started.elapsed() >= STOP_TIMEOUT {
            return Err(error("timed out waiting for the Gondolin VM to stop").into());
        }
        thread::sleep(POLL);
    }
    Ok(())
}

/// Stream retained VM logs, optionally waiting for a running worker.
///
/// # Errors
/// Reports a missing run or input/output failures.
pub fn logs(task: &Path, follow: bool) -> Result<(), CommandError> {
    let state = state_for(task)?;
    let mut log = File::open(state.join("output.log")).map_err(GondolinError::State)?;
    let mut output = io::stdout().lock();
    loop {
        io::copy(&mut log, &mut output).map_err(GondolinError::State)?;
        output.flush().map_err(GondolinError::State)?;
        if !follow || !active(&state)? {
            io::copy(&mut log, &mut output).map_err(GondolinError::State)?;
            return Ok(());
        }
        thread::sleep(POLL);
    }
}

/// Open a task's retained output for dashboard summaries.
///
/// # Errors
/// Reports a missing run or inaccessible log.
pub fn open_log(task: &Path) -> Result<File, GondolinError> {
    File::open(state_for(task)?.join("output.log")).map_err(GondolinError::State)
}

/// Write a status snapshot for the retained Gondolin run.
///
/// # Errors
/// Reports a missing run or invalid status metadata.
pub fn health(task: &Path, json: bool, mut output: impl Write) -> Result<(), CommandError> {
    let state = state_for(task)?;
    let request = plan(&state)?;
    let code = match fs::read_to_string(state.join("exit")) {
        Ok(value) => Some(
            value
                .trim()
                .parse::<u8>()
                .map_err(|_| error("invalid VM exit status"))?,
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(GondolinError::State(err).into()),
    };
    let phase = if active(&state)? {
        "running"
    } else if artifact(request.output.as_deref(), "DONE")?.is_some() {
        "done"
    } else if state.join("stop").exists() {
        "stopped"
    } else if code == Some(77) {
        "login-required"
    } else {
        "exited"
    };
    let (activity, retry_at) = recent_activity(&state)?;
    let blocker = read_blocker(request.output.as_deref())?;
    if json {
        serde_json::to_writer(
            &mut output,
            &Status {
                phase,
                exit_code: code,
                activity,
                retry_at,
                blocker,
            },
        )
        .map_err(GondolinError::Request)?;
        writeln!(output).map_err(GondolinError::State)?;
    } else {
        writeln!(output, "phase: {phase}").map_err(GondolinError::State)?;
        if let Some(code) = code {
            writeln!(output, "exit code: {code}").map_err(GondolinError::State)?;
        }
        if let Some(activity) = activity {
            writeln!(output, "activity: {activity}").map_err(GondolinError::State)?;
        }
        if let Some(timestamp) = retry_at {
            writeln!(output, "retry at: {timestamp}").map_err(GondolinError::State)?;
        }
        if let Some(blocker) = blocker {
            writeln!(output, "blocker: {blocker}").map_err(GondolinError::State)?;
        }
    }
    Ok(())
}

fn artifact(output: Option<&Path>, name: &str) -> Result<Option<File>, GondolinError> {
    let Some(output) = output else {
        return Ok(None);
    };
    let directory = match open(
        output,
        OFlags::from_iter([
            OFlags::RDONLY,
            OFlags::DIRECTORY,
            OFlags::NOFOLLOW,
            OFlags::CLOEXEC,
        ]),
        Mode::empty(),
    ) {
        Ok(directory) => directory,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(err) => return Err(GondolinError::State(err.into())),
    };
    let file = match openat(
        directory,
        name,
        OFlags::from_iter([
            OFlags::RDONLY,
            OFlags::NOFOLLOW,
            OFlags::NONBLOCK,
            OFlags::CLOEXEC,
        ]),
        Mode::empty(),
    ) {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => return Ok(None),
        Err(err) => return Err(GondolinError::State(err.into())),
    };
    Ok(file
        .metadata()
        .map_err(GondolinError::State)?
        .is_file()
        .then_some(file))
}

fn read_blocker(output: Option<&Path>) -> Result<Option<String>, GondolinError> {
    const MAX_BYTES: u64 = 16_384;
    let Some(file) = artifact(output, "BLOCKERS.md")? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(GondolinError::State)?;
    let note: String = String::from_utf8_lossy(&bytes)
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    Ok((!note.is_empty()).then_some(note))
}

fn recent_activity(state: &Path) -> Result<(Option<String>, Option<u64>), GondolinError> {
    const MAX_BYTES: u64 = 131_072;
    let mut file = File::open(state.join("output.log")).map_err(GondolinError::State)?;
    let length = file.metadata().map_err(GondolinError::State)?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(MAX_BYTES)))
        .map_err(GondolinError::State)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(GondolinError::State)?;
    Ok(bytes
        .rsplit(|byte| *byte == b'\n')
        .filter_map(LogEvent::parse)
        .find_map(|event| {
            event
                .supervisor_phase()
                .map(|phase| (Some(phase.to_owned()), event.until))
        })
        .unwrap_or_default())
}

impl VmWorkerArgs {
    /// Own the run and disk locks until Gondolin closes the VM.
    ///
    /// # Errors
    /// Reports invalid state, lock failures and SDK launch errors.
    pub fn execute(&self) -> Result<u8, CommandError> {
        ensure_private_directory(&self.state)?;
        let _worker = lock_path(&self.state.join("worker.lock"))?;
        let request = plan(&self.state)?;
        let disk = request
            .disk
            .as_ref()
            .ok_or_else(|| error("missing retained VM disk"))?;
        let _disk = lock_path(&disk.with_extension("lock"))?;
        fs::write(self.state.join("ready"), []).map_err(GondolinError::State)?;
        let status = run(&request);
        fs::write(
            self.state.join("exit"),
            status.as_ref().copied().unwrap_or(1).to_string(),
        )
        .map_err(GondolinError::State)?;
        Ok(status?)
    }
}

fn supervisor_args(config: &Config) -> Vec<String> {
    let recovery = &config.recovery;
    let mode = if recovery.resume_session {
        SessionMode::Resume
    } else {
        SessionMode::Fresh
    };
    let auth = if matches!(config.agent, Agent::Claude) {
        format!(
            "(cd /tmp && claude auth status --json) | /data/control/agentbox {CHECK_AUTH_COMMAND}\n"
        )
    } else {
        String::new()
    };
    let shell = format!(
        "{SUBSCRIPTION_ENV}if [ -f \"$AGENTBOX_OUT/DONE\" ]; then exit 0; fi\n{auth}exec /data/control/agentbox {SUPERVISE_COMMAND} \"$@\""
    );
    let mut args = vec![
        "/bin/sh".into(),
        "-ec".into(),
        shell,
        "agentbox".into(),
        recovery.attempts.to_string(),
        recovery.timeout_seconds.to_string(),
        mode.as_str().into(),
        "/data/control/PROMPT.md".into(),
        config.agent.name().into(),
    ];
    args.extend(
        config
            .agent
            .start_args()
            .iter()
            .map(|arg| (*arg).to_owned()),
    );
    args
}

fn state_for(task: &Path) -> Result<PathBuf, GondolinError> {
    let state = resolve(task, "task", true)?
        .join(".agentbox-gondolin")
        .join("run");
    if !state.join("launch.json").is_file() {
        return Err(error("no retained Gondolin run for this task"));
    }
    Ok(state)
}

fn plan(state: &Path) -> Result<Request, GondolinError> {
    let bytes = fs::read(state.join("launch.json")).map_err(GondolinError::State)?;
    serde_json::from_slice(&bytes).map_err(GondolinError::Request)
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<(), GondolinError> {
    let parent = path
        .parent()
        .ok_or_else(|| error("invalid run state path"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(GondolinError::State)?;
    serde_json::to_writer(&mut file, value).map_err(GondolinError::Request)?;
    file.persist(path)
        .map_err(|err| GondolinError::State(err.error))?;
    Ok(())
}

fn active(state: &Path) -> Result<bool, GondolinError> {
    match lock_path(&state.join("worker.lock")) {
        Ok(_) => Ok(false),
        Err(GondolinError::StateBusy(_)) => Ok(true),
        Err(err) => Err(err),
    }
}

fn spawn_worker(state: &Path, append: bool) -> Result<(), GondolinError> {
    for name in ["stop", "exit", "ready"] {
        match fs::remove_file(state.join(name)) {
            Ok(()) => (),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(GondolinError::State(err)),
        }
    }
    let output = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .mode(0o600)
        .open(state.join("output.log"))
        .map_err(GondolinError::State)?;
    let stderr = output.try_clone().map_err(GondolinError::State)?;
    let mut child = Command::new(env::current_exe().map_err(GondolinError::State)?)
        .arg("__vm-worker")
        .arg(state)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(stderr)
        .spawn()
        .map_err(GondolinError::Launch)?;
    let started = Instant::now();
    while !state.join("ready").is_file() {
        if child.try_wait().map_err(GondolinError::State)?.is_some() {
            return Err(error("VM worker exited before launch; see agentbox logs"));
        }
        if started.elapsed() >= START_TIMEOUT {
            child.kill().map_err(GondolinError::State)?;
            child.wait().map_err(GondolinError::State)?;
            return Err(error("VM worker did not acknowledge launch"));
        }
        thread::sleep(POLL);
    }
    Ok(())
}

fn error(message: impl Into<String>) -> GondolinError {
    GondolinError::Lifecycle(message.into())
}

fn registry() -> Result<PathBuf, GondolinError> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .ok_or_else(|| error("no host state directory is configured"))?;
    Ok(base.join("agentbox/gondolin-runs"))
}

fn register(task: &Path) -> Result<(), GondolinError> {
    let directory = registry()?;
    let parent = directory
        .parent()
        .ok_or_else(|| error("invalid registry path"))?;
    fs::create_dir_all(parent).map_err(GondolinError::State)?;
    ensure_private_directory(&directory)?;
    let key = Sha256::digest(task.as_os_str().as_encoded_bytes());
    write_json(&directory.join(format!("{key:x}.json")), &task)
}
