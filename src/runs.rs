//! Keep a task's retained background run: its launch plan, worker, registry
//! entry and status.

use crate::runner::events::{LogEvent, SupervisorEvent};
use crate::runner::{DONE, LOGIN_REQUIRED};
use crate::vm::{GondolinError, Request, STATE_DIR, ensure_private_directory, lock_path};
use fs_err::os::unix::fs::OpenOptionsExt;
use fs_err::{self as fs, File, OpenOptions};
use rustix::fs::{FlockOperation, Mode, OFlags, flock, open, openat};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::env;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Interval between checks of a run's markers and locks.
pub const POLL: Duration = Duration::from_millis(50);
/// Hidden command that owns a background run's VM and locks.
pub const VM_WORKER_COMMAND: &str = "__vm-worker";
/// Most bytes of PROGRESS.md, counted from its end, that the dashboard reads.
/// It keeps a runaway file from making every page load slow.
pub const PROGRESS_BYTES: u64 = 1024 * 1024;

/// A run's private state directory and the files Agentbox keeps in it.
pub struct RunState {
    /// Owner-only directory inside the task's private state.
    dir: PathBuf,
}

/// State of the retained run, independent of the latest log activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, strum::Display)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum Phase {
    Running,
    Done,
    Stopped,
    LoginRequired,
    Exited,
}

/// Visible part of PROGRESS.md and its modification time.
pub struct Progress {
    /// Trimmed whole lines within the byte limit.
    pub text: String,
    /// Last modification in Unix seconds.
    pub modified: Option<u64>,
}

/// Snapshot of a retained run, printed by `health` and the dashboard.
#[derive(Serialize)]
pub struct Status {
    /// Run state derived from worker state, completion, and exit records.
    phase: Phase,
    /// Most recent recorded bridge exit code, if the worker wrote one.
    exit_code: Option<u8>,
    /// Latest phase reported by the guest supervisor.
    activity: Option<String>,
    /// Unix timestamp when the supervisor expects to try the next turn.
    retry_at: Option<u64>,
    /// Sanitized excerpt from the task's BLOCKERS.md, when available.
    blocker: Option<String>,
}

impl RunState {
    /// Return the run state inside a task's private state directory.
    pub fn new(private_state: &Path) -> Self {
        Self::from_dir(private_state.join("run"))
    }

    /// Use a run state directory passed to the worker.
    pub fn from_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Find the run state of a task with a retained run.
    ///
    /// # Errors
    ///
    /// Reports a task directory that cannot be resolved or has no run.
    pub fn of_task(task: &Path) -> Result<Self, GondolinError> {
        let state = Self::new(&crate::vm::resolve(task, "task", true)?.join(STATE_DIR));
        if !state.launch_plan().is_file() {
            return Err(GondolinError::NoRun);
        }
        Ok(state)
    }

    /// The run state directory itself.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The saved request that `resume` relaunches.
    pub fn launch_plan(&self) -> PathBuf {
        self.dir.join("launch.json")
    }

    /// The worker's combined stdout and stderr.
    pub fn log(&self) -> PathBuf {
        self.dir.join("output.log")
    }

    /// The lock a worker holds while its VM runs.
    pub fn worker_lock(&self) -> PathBuf {
        self.dir.join("worker.lock")
    }

    /// The lock that serializes start, stop and resume.
    pub fn transition_lock(&self) -> PathBuf {
        self.dir.join("transition.lock")
    }

    /// The marker `stop` writes and the bridge polls for.
    pub fn stop_marker(&self) -> PathBuf {
        self.dir.join("stop")
    }

    /// The bridge exit code the worker records.
    pub fn exit_record(&self) -> PathBuf {
        self.dir.join("exit")
    }

    /// The marker a worker writes once it holds its locks.
    pub fn ready_marker(&self) -> PathBuf {
        self.dir.join("ready")
    }

    /// The directory with the guest's supervisor binary and prompt.
    pub fn control(&self) -> PathBuf {
        self.dir.join("control")
    }

    /// Read the launch plan saved when the run started.
    ///
    /// # Errors
    ///
    /// Reports an unreadable plan or one written by another Agentbox version.
    pub fn plan(&self) -> Result<Request, GondolinError> {
        let bytes = fs::read(self.launch_plan())?;
        serde_json::from_slice(&bytes).map_err(GondolinError::LaunchPlan)
    }

    /// Report whether a worker holds the run's lock.
    ///
    /// # Errors
    ///
    /// Reports a lock file that cannot be opened.
    pub fn active(&self) -> Result<bool, GondolinError> {
        match lock_path(&self.worker_lock()) {
            // A concurrent fork can keep a duplicate descriptor until exec.
            // Release the probe before another request checks the same run.
            Ok(lock) => {
                flock(&lock, FlockOperation::Unlock).map_err(|error| {
                    GondolinError::File("unlock", self.worker_lock(), error.into())
                })?;
                Ok(false)
            }
            Err(GondolinError::StateBusy(_)) => Ok(true),
            Err(err) => Err(err),
        }
    }

    /// Open the worker's output log.
    ///
    /// # Errors
    ///
    /// Reports a log that cannot be opened.
    pub fn open_log(&self) -> Result<File, GondolinError> {
        Ok(File::open(self.log())?)
    }

    /// Start a detached worker for the saved plan and wait until it holds its
    /// locks. `append` keeps the existing log, as a resume does.
    ///
    /// # Errors
    ///
    /// Reports a worker that fails to start or to acknowledge the launch.
    pub fn spawn_worker(&self, append: bool) -> Result<(), GondolinError> {
        /// How long the worker may take to take its locks and report ready.
        const START_TIMEOUT: Duration = Duration::from_secs(5);
        for marker in [self.stop_marker(), self.exit_record(), self.ready_marker()] {
            match fs::remove_file(marker) {
                Ok(()) => (),
                Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                Err(err) => return Err(err.into()),
            }
        }
        let output = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .mode(0o600)
            .open(self.log())?;
        let stderr = output.try_clone()?;
        let mut child = Command::new(env::current_exe().map_err(GondolinError::CurrentExe)?)
            .arg(VM_WORKER_COMMAND)
            .arg(&self.dir)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(output.into_file())
            .stderr(stderr.into_file())
            .spawn()
            .map_err(GondolinError::Worker)?;
        let started = Instant::now();
        while !self.ready_marker().is_file() {
            if child.try_wait().map_err(GondolinError::Worker)?.is_some() {
                return Err(GondolinError::WorkerExited);
            }
            if started.elapsed() >= START_TIMEOUT {
                child.kill().map_err(GondolinError::Worker)?;
                child.wait().map_err(GondolinError::Worker)?;
                return Err(GondolinError::WorkerTimeout);
            }
            thread::sleep(POLL);
        }
        Ok(())
    }

    /// Read the bridge exit code the worker recorded, if any.
    ///
    /// # Errors
    ///
    /// Reports an unreadable or malformed exit record.
    fn exit_code(&self) -> Result<Option<u8>, GondolinError> {
        let value = match fs::read_to_string(self.exit_record()) {
            Ok(value) => value,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let code = value
            .trim()
            .parse()
            .map_err(|_| GondolinError::InvalidExit)?;
        Ok(Some(code))
    }

    /// Find the latest supervisor phase and retry time in the end of the log.
    ///
    /// # Errors
    ///
    /// Reports a log that cannot be read.
    fn recent_activity(&self) -> Result<Option<SupervisorEvent>, GondolinError> {
        const MAX_BYTES: u64 = 131_072;
        let mut file = self.open_log()?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(MAX_BYTES)))?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES).read_to_end(&mut bytes)?;
        Ok(bytes
            .rsplit(|byte| *byte == b'\n')
            .find_map(|line| match LogEvent::parse(line)? {
                LogEvent::Supervisor(event) => Some(event),
                _ => None,
            }))
    }
}

impl Status {
    /// Read the status of a task's retained run.
    ///
    /// # Errors
    ///
    /// Reports a missing run or invalid status metadata.
    pub fn read(task: &Path) -> Result<Self, GondolinError> {
        let state = RunState::of_task(task)?;
        let exit_code = state.exit_code()?;
        let output = task.join("out");
        let phase = if state.active()? {
            Phase::Running
        } else if artifact(&output, DONE)?.is_some() {
            Phase::Done
        } else if state.stop_marker().exists() {
            Phase::Stopped
        } else if exit_code == Some(LOGIN_REQUIRED) {
            Phase::LoginRequired
        } else {
            Phase::Exited
        };
        let event = state.recent_activity()?;
        Ok(Self {
            phase,
            exit_code,
            activity: event.map(|e| e.to_string()),
            retry_at: event.and_then(SupervisorEvent::until),
            blocker: read_blocker(&output)?,
        })
    }

    /// Return the run's phase, such as `running` or `stopped`.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Return the bridge exit code the worker recorded, if any.
    pub fn exit_code(&self) -> Option<u8> {
        self.exit_code
    }

    /// Return the excerpt of the task's BLOCKERS.md, when it has one.
    pub fn blocker(&self) -> Option<&str> {
        self.blocker.as_deref()
    }

    /// Write the status as one JSON line or as `key: value` lines.
    ///
    /// # Errors
    ///
    /// Reports a failed write.
    pub fn write(&self, json: bool, mut output: impl Write) -> Result<(), GondolinError> {
        if json {
            let text =
                serde_json::to_string(self).expect("health contains only strings and integers");
            return writeln!(output, "{text}").map_err(GondolinError::Stdout);
        }
        let mut lines = vec![format!("phase: {}", self.phase)];
        lines.extend(self.exit_code.map(|code| format!("exit code: {code}")));
        lines.extend(
            self.activity
                .as_ref()
                .map(|activity| format!("activity: {activity}")),
        );
        lines.extend(self.retry_at.map(|time| format!("retry at: {time}")));
        lines.extend(
            self.blocker
                .as_ref()
                .map(|blocker| format!("blocker: {blocker}")),
        );
        writeln!(output, "{}", lines.join("\n")).map_err(GondolinError::Stdout)
    }
}

/// Replace a JSON file atomically.
///
/// # Errors
///
/// Reports an encoding error or a failed write.
///
/// # Panics
///
/// Panics if the file path has no parent directory.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<(), GondolinError> {
    let parent = path
        .parent()
        .expect("run state files have a parent directory");
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| GondolinError::File("create temporary file in", parent.into(), e))?;
    serde_json::to_writer(&mut file, value).map_err(|err| GondolinError::Save(path.into(), err))?;
    file.persist(path)
        .map_err(|err| GondolinError::File("replace", path.into(), err.error))?;
    Ok(())
}

/// Record a task in the host registry read by the dashboard.
///
/// # Errors
///
/// Reports an unavailable or unsafe registry directory.
pub fn register(task: &Path) -> Result<(), GondolinError> {
    let directory = registry()?;
    let parent = directory.parent().expect("registry has a parent");
    fs::create_dir_all(parent)?;
    ensure_private_directory(&directory)?;
    write_json(&record_path(&directory, task), &task)
}

/// Locate only the record keyed by the canonical task path.
pub fn record_path(directory: &Path, task: &Path) -> PathBuf {
    let key = Sha256::digest(task.as_os_str().as_encoded_bytes());
    directory.join(format!("{key:x}.json"))
}

/// Read the registered tasks that still have a retained run.
///
/// # Errors
///
/// Reports unavailable registry metadata or an invalid record.
pub fn registered_tasks(directory: &Path) -> Result<Vec<PathBuf>, GondolinError> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let mut tasks = Vec::new();
    for entry in entries {
        let entry = entry?;
        let is_record = entry.path().extension().is_some_and(|ext| ext == "json")
            && entry.file_type()?.is_file();
        if !is_record {
            continue;
        }
        let bytes = fs::read(entry.path())?;
        let task: PathBuf = serde_json::from_slice(&bytes).map_err(GondolinError::Registry)?;
        if RunState::new(&task.join(STATE_DIR)).launch_plan().is_file() {
            tasks.push(task);
        }
    }
    tasks.sort();
    Ok(tasks)
}

/// Open a regular file in the agent-written output directory without
/// following symlinks.
///
/// # Errors
///
/// Reports an output directory or file that cannot be opened.
pub fn artifact(output: &Path, name: &str) -> Result<Option<File>, GondolinError> {
    let directory = match open(
        output,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(directory) => directory,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(err) => return Err(GondolinError::File("open", output.into(), err.into())),
    };
    let file = match openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => File::from_parts(file.into(), output.join(name)),
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => return Ok(None),
        Err(err) => return Err(GondolinError::File("open", output.join(name), err.into())),
    };
    let is_file = file.metadata()?.is_file();
    Ok(is_file.then_some(file))
}

/// Locate the host registry when state or home is configured.
///
/// # Errors
///
/// Reports a missing state and home directory.
pub fn registry() -> Result<PathBuf, GondolinError> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .ok_or(GondolinError::NoStateDirectory)?;
    Ok(base.join("agentbox/gondolin-runs"))
}

/// Read a printable excerpt of the agent's BLOCKERS.md.
///
/// # Errors
///
/// Reports a file that cannot be read.
fn read_blocker(output: &Path) -> Result<Option<String>, GondolinError> {
    const MAX_BYTES: u64 = 16_384;
    let Some(file) = artifact(output, "BLOCKERS.md")? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes)?;
    let note = printable(&bytes);
    Ok((!note.is_empty()).then_some(note))
}

/// Read the agent's PROGRESS.md, or its whole lines within the last
/// [`PROGRESS_BYTES`], and the time it last changed, in Unix seconds.
///
/// # Errors
///
/// Reports a file that cannot be read.
pub fn read_progress(output: &Path) -> Result<Option<Progress>, GondolinError> {
    let Some(mut file) = artifact(output, "PROGRESS.md")? else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    // Include the preceding byte. A newline there means the first
    // retained line fits exactly within the limit.
    let start = metadata.len().saturating_sub(PROGRESS_BYTES + 1);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(PROGRESS_BYTES + 1).read_to_end(&mut bytes)?;
    let lines = if metadata.len() > PROGRESS_BYTES {
        bytes
            .splitn(2, |byte| *byte == b'\n')
            .nth(1)
            .unwrap_or_default()
    } else {
        &bytes
    };
    let tail = printable(lines);
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs());
    Ok((!tail.trim().is_empty()).then(|| Progress {
        text: tail.trim().to_owned(),
        modified,
    }))
}

/// Decode agent-written bytes as trimmed text without control characters
/// other than newlines and tabs.
fn printable(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

#[cfg(test)]
mod tests;
