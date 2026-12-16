//! Build Docker commands for provider login and background tasks.

use crate::config::{Config, Limits, WorkspaceMode};
use crate::runner::{SUPERVISE_COMMAND, SessionMode};
use serde::{Deserialize, Serialize};
use std::io::{self, IsTerminal, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// A run input or Docker operation failed.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("cannot locate agentbox executable: {0}")]
    Executable(#[source] io::Error),
    #[error("cannot resolve {path}: {source}")]
    Resolve { path: PathBuf, source: io::Error },
    #[error("Docker mount requires a UTF-8 path without commas, quotes or line breaks: {0:?}")]
    Mount(PathBuf),
    #[error("cannot create output directory {path}: {source}")]
    Output { path: PathBuf, source: io::Error },
    #[error("cannot inspect run: {0}")]
    Inspect(#[from] io::Error),
    #[error("docker inspect failed: {0}")]
    Docker(String),
    #[error("unexpected Docker run metadata")]
    Metadata,
    #[error("cannot resume a run in state {0}")]
    Resume(String),
}

/// Container operations that start a new sandbox.
#[derive(Clone, Copy)]
pub enum Mode {
    /// Authenticate the selected CLI without mounting any run files.
    Login,
    /// Run one agent in the background with a persistent project.
    Start,
}

/// Configure Docker isolation, resource limits and the agent home.
///
/// # Errors
///
/// Returns an error if either input cannot be resolved or encoded.
fn container(task_dir: &Path, config: &Config, mode: Mode) -> Result<Command, SandboxError> {
    let mut docker = Command::new("docker");
    if let Mode::Start = mode {
        let task_dir = canonical_path(task_dir)?;
        let name = container_name(&task_dir);
        let title = task_dir.file_name().unwrap_or_default().to_string_lossy();
        docker.args([
            "run",
            "--detach",
            "--init",
            "--pull=never",
            "--name",
            &name,
            "--label",
            &format!("agentbox.run={name}"),
            &format!("--label=agentbox.agent={}", config.agent),
            &format!("--label=agentbox.title={title}"),
            "--tmpfs=/tmp:nosuid,nodev",
            "--env=AGENTBOX_OUT=/workspace/out",
        ]);
    } else {
        docker.args(["run", "--rm", "--pull=never", "--interactive"]);
        if io::stdin().is_terminal() {
            docker.arg("--tty");
        }
    }
    apply_limits(&mut docker, &config.limits);
    let volume = volume_name(task_dir, &config.workspace_dir)?;
    docker.args([
        "--network=bridge",
        "--env=HOME=/agent-home",
        "--mount",
        &format!(
            "type=volume,src={volume}-{}-home,dst=/agent-home,volume-nocopy",
            config.agent
        ),
    ]);
    docker.args([
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
    ]);
    Ok(docker)
}

/// Translate the configured resource limits into Docker flags.
fn apply_limits(docker: &mut Command, limits: &Limits) {
    if let Some(memory) = limits.memory_gib {
        // Docker counts RAM and swap together for --memory-swap.
        let total = u32::from(memory.get()) + u32::from(limits.swap_gib.unwrap_or(0));
        docker
            .arg(format!("--memory={memory}g"))
            .arg(format!("--memory-swap={total}g"));
    }
    if let Some(cpus) = limits.cpus {
        docker.arg(format!("--cpus={cpus}"));
    }
    if let Some(pids) = limits.pids {
        docker.arg(format!("--pids-limit={pids}"));
    }
}

/// Login runs without mounting run files or retaining provider output.
fn login_command(mut docker: Command, config: &Config) -> Command {
    docker.args([
        "--tmpfs=/tmp:nosuid,nodev",
        "--log-driver=none",
        "--workdir=/tmp",
        &format!("--entrypoint={}", config.agent),
        &config.image,
    ]);
    docker.args(config.agent.login_args());
    docker
}

/// Mount the inputs needed by this command and select its entry point.
///
/// # Errors
///
/// Returns an error for invalid mounts or inaccessible output.
pub fn run(task_dir: &Path, config: &Config, mode: Mode) -> Result<Command, SandboxError> {
    let mut docker = container(task_dir, config, mode)?;
    if matches!(mode, Mode::Login) {
        return Ok(login_command(docker, config));
    }
    let name = volume_name(task_dir, &config.workspace_dir)?;
    let output_dir = &config.output_dir;
    let source = mount_source(output_dir)?;
    std::fs::create_dir_all(output_dir).map_err(|source| SandboxError::Output {
        path: output_dir.clone(),
        source,
    })?;
    docker.args([
        "--mount",
        &format!("type=bind,src={source},dst=/workspace/out,bind-recursive=disabled"),
        "--mount",
        &format!("type=volume,src={name},dst=/workspace,volume-nocopy"),
    ]);
    let prepare = match config.workspace_mode {
        WorkspaceMode::Copy => {
            docker.args([
                "--workdir=/workspace",
                "--mount",
                &mount(&config.workspace_dir, "/source")?,
            ]);
            PREPARE
        }
        WorkspaceMode::Host => {
            mount_checkout(&mut docker, &config.workspace_dir)?;
            ""
        }
    };
    if config.recovery.is_some() {
        // The host executable supplies the supervisor to images that only contain the agent CLI.
        let executable = std::env::current_exe().map_err(SandboxError::Executable)?;
        docker.arg("--mount").arg(mount(&executable, "/agentbox")?);
    }
    for reference in &config.references {
        docker.arg("--mount").arg(mount(
            &reference.directory,
            &format!("/refs/{}", reference.name),
        )?);
    }
    docker.args([
        "--mount",
        &mount(&config.prompt, "/PROMPT.md")?,
        "--entrypoint=/bin/sh",
        &config.image,
    ]);
    log::info!("workspace volume: {name}");
    start_command(&mut docker, config, prepare);
    Ok(docker)
}

/// Attach the checkout and its Git database while protecting hooks and config.
///
/// # Errors
///
/// Returns an error for inaccessible paths or paths that cannot be encoded for Docker.
fn mount_checkout(docker: &mut Command, workspace_dir: &Path) -> Result<(), SandboxError> {
    let workspace_dir = canonical_path(workspace_dir)?;
    let root = mount_source(&workspace_dir)?;
    docker.args([
        "--workdir=/workspace/project",
        "--mount",
        &format!("type=bind,src={root},dst=/workspace/project,bind-recursive=disabled"),
        "--mount",
        &format!("type=bind,src={root}/.git,dst=/workspace/project/.git,bind-recursive=disabled"),
        "--mount",
        &mount(
            &workspace_dir.join(".git/config"),
            "/workspace/project/.git/config",
        )?,
        "--mount",
        &mount(
            &workspace_dir.join(".git/hooks"),
            "/workspace/project/.git/hooks",
        )?,
        // Rootful Docker can run as a different UID from the checkout's owner.
        "--env=GIT_CONFIG_COUNT=1",
        "--env=GIT_CONFIG_KEY_0=safe.directory",
        "--env=GIT_CONFIG_VALUE_0=/workspace/project",
    ]);
    Ok(())
}

/// Select the provider command and optionally supervise it.
fn start_command(docker: &mut Command, config: &Config, prepare: &str) {
    // Keep prompt text out of shell syntax. Exit 75 means a clean but unfinished turn.
    const RUN: &str = r#"mkdir -p "$HOME" "$AGENTBOX_OUT"
if [ -f "$AGENTBOX_OUT/DONE" ]; then exit 0; fi
"$@" < /PROMPT.md || exit 1
if [ ! -f "$AGENTBOX_OUT/DONE" ]; then exit 75; fi"#;

    // The shell takes the first argument after its script as $0. The placeholder
    // keeps all supervisor settings and provider arguments available in "$@".
    if let Some(policy) = &config.recovery {
        let mode = if policy.resume_session {
            SessionMode::Resume
        } else {
            SessionMode::Fresh
        };
        docker.args([
            "-ec",
            &format!("{prepare}exec /agentbox {SUPERVISE_COMMAND} \"$@\""),
            "agentbox",
            &policy.attempts.to_string(),
            &policy.timeout_seconds.to_string(),
            mode.as_str(),
            "/PROMPT.md",
        ]);
    } else {
        docker.args(["-ec", &format!("{prepare}{RUN}"), "agentbox"]);
    }
    docker
        .arg(config.agent.name())
        .args(config.agent.start_args());
}

/// Publish the project only when the entire copy succeeds.
const PREPARE: &str = r#"if [ ! -d project ]; then
    staging=$(mktemp -d .init.XXXXXX)
    cp -RP /source/. "$staging/"
    mv -T "$staging" project
fi
cd project
"#;

/// Resolve a Docker input or report the path that failed.
fn canonical_path(path: &Path) -> Result<PathBuf, SandboxError> {
    path.canonicalize().map_err(|source| SandboxError::Resolve {
        path: path.into(),
        source,
    })
}

/// Identify the run independently of edits to its manifest.
///
/// # Errors
///
/// Returns an error if the task directory cannot be resolved.
pub fn run_name(task_dir: &Path) -> Result<String, SandboxError> {
    Ok(container_name(&canonical_path(task_dir)?))
}

/// Derive the container name from the canonical task directory.
fn container_name(task_dir: &Path) -> String {
    format!(
        "agentbox-{}",
        blake3::hash(task_dir.as_os_str().as_encoded_bytes())
    )
}

/// Derive a stable volume name from the canonical task and workspace paths.
///
/// # Errors
///
/// Returns an error if either path cannot be resolved.
fn volume_name(task_dir: &Path, workspace_dir: &Path) -> Result<String, SandboxError> {
    let mut hash = blake3::Hasher::new();
    for path in [task_dir, workspace_dir] {
        let absolute = canonical_path(path)?;
        hash.update(absolute.as_os_str().as_encoded_bytes())
            .update(&[0]);
    }
    Ok(format!("agentbox-{}", hash.finalize().to_hex()))
}

/// Encode one read-only mount without including nested mounts.
///
/// # Errors
///
/// Returns an error for inaccessible paths or unsupported CSV characters.
fn mount(path: &Path, target: &str) -> Result<String, SandboxError> {
    let source = canonical_path(path)?;
    let value = mount_source(&source)?;
    Ok(format!(
        "type=bind,src={value},dst={target},readonly,bind-recursive=disabled"
    ))
}

/// Docker parses --mount as CSV even when no shell is involved.
///
/// # Errors
///
/// Returns an error for paths that cannot be encoded as one field.
fn mount_source(path: &Path) -> Result<&str, SandboxError> {
    path.to_str()
        .filter(|s| !s.contains([',', '"', '\n', '\r']))
        .ok_or_else(|| SandboxError::Mount(path.into()))
}

/// Operations on an existing run container.
#[derive(Clone, Copy)]
pub enum Action {
    /// Restart a stopped container whose task is unfinished.
    Resume,
    /// Stop the task's container.
    Stop,
    /// Print captured sandbox output.
    Logs,
    /// Print captured sandbox output and stream new messages.
    Follow,
}

/// Docker's recorded lifecycle details for a sandbox.
#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "PascalCase"))]
pub struct ContainerState {
    /// Docker lifecycle state.
    pub status: String,
    /// Exit code recorded by Docker.
    pub exit_code: Option<u64>,
    /// Whether Docker recorded an OOM kill.
    #[serde(rename(deserialize = "OOMKilled"), default)]
    pub oom_killed: bool,
    /// Time the container last started.
    pub started_at: Option<String>,
    /// Time the container last exited.
    pub finished_at: Option<String>,
    /// Error text Docker attached to the container state.
    pub error: Option<String>,
}

impl ContainerState {
    /// Translate the container state into the Agentbox task state.
    pub fn phase(&self) -> &str {
        phase(&self.status, self.exit_code, self.oom_killed)
    }
}

/// A container whose ownership label matches the run.
#[derive(Deserialize)]
pub struct ContainerInfo {
    /// Immutable Docker container ID.
    pub id: String,
    owner: String,
    /// Provider name recorded when the run started.
    pub agent: String,
    /// Display title recorded when the run started.
    pub title: String,
    /// Docker's lifecycle details.
    pub state: ContainerState,
}

/// Run a one-shot Docker inspection or diagnostic with a wall-clock limit.
///
/// # Errors
///
/// Returns an error if Docker cannot run, exceeds the time or output limit, or cannot be read.
pub fn probe(args: &[&str]) -> io::Result<Output> {
    const TIMEOUT: Duration = Duration::from_secs(5);
    const POLL: Duration = Duration::from_millis(25);
    const MAX_OUTPUT: u64 = 1024 * 1024;
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < TIMEOUT => thread::sleep(POLL),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result.err().unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "Docker probe timed out")
                }));
            }
        }
    };
    let read = |file: &mut std::fs::File| -> io::Result<Vec<u8>> {
        file.rewind()?;
        let mut bytes = Vec::new();
        file.take(MAX_OUTPUT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_OUTPUT {
            return Err(io::Error::other("Docker probe output exceeded the limit"));
        }
        Ok(bytes)
    };
    Ok(Output {
        status,
        stdout: read(&mut stdout)?,
        stderr: read(&mut stderr)?,
    })
}

/// Inspect one sandbox and verify its ownership before reading or operating on it.
///
/// # Errors
///
/// Returns an error if the probe fails or the response does not identify the expected run.
pub fn inspect(target: &str, owner: &str) -> Result<ContainerInfo, SandboxError> {
    const TEMPLATE: &str = concat!(
        r#"{"id":{{json .Id}},"owner":{{json (index .Config.Labels "agentbox.run")}},"#,
        r#""agent":{{json (index .Config.Labels "agentbox.agent")}},"#,
        r#""title":{{json (index .Config.Labels "agentbox.title")}},"state":{{json .State}}}"#,
    );
    let output = probe(&["container", "inspect", "--format", TEMPLATE, target])?;
    if !output.status.success() {
        return Err(SandboxError::Docker(
            String::from_utf8_lossy(&output.stderr).trim().into(),
        ));
    }
    let info: ContainerInfo =
        serde_json::from_slice(&output.stdout).map_err(|_| SandboxError::Metadata)?;
    if info.id.is_empty() || info.owner != owner {
        return Err(SandboxError::Metadata);
    }
    Ok(info)
}

/// Inspect the retained container and operate on its immutable ID.
///
/// # Errors
///
/// Returns an error if Docker cannot find the run, the ownership label
/// does not match, or the current state does not permit resuming.
pub fn manage(task_dir: &Path, action: Action) -> Result<Command, SandboxError> {
    let name = run_name(task_dir)?;
    let info = inspect(&name, &name)?;
    let mut docker = Command::new("docker");
    match action {
        Action::Resume if info.state.status != "exited" || info.state.phase() == "done" => {
            return Err(SandboxError::Resume(info.state.phase().into()));
        }
        Action::Resume => docker.arg("start"),
        Action::Stop => docker.arg("stop"),
        Action::Logs => docker.arg("logs"),
        Action::Follow => docker.args(["logs", "--follow"]),
    };
    docker.arg(info.id);
    Ok(docker)
}

/// Report the same run phase in the CLI and the dashboard.
fn phase(state: &str, code: Option<u64>, oom: bool) -> &str {
    match (state, code) {
        ("exited", _) if oom => "out-of-memory",
        ("exited", Some(0)) => "done",
        ("exited", Some(75)) => "incomplete",
        ("exited", Some(76)) => "limited",
        ("exited", Some(77)) => "login-required",
        ("exited", Some(143 | 137)) => "interrupted",
        ("exited", _) => "failed",
        _ => state,
    }
}
