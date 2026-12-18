//! Launch and manage Docker sandboxes for provider login and background tasks.

use crate::agent::Agent;
use crate::commands::CHECK_AUTH_COMMAND;
use crate::config::{Config, WorkspaceMode};
use crate::runner::{SUPERVISE_COMMAND, SessionMode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, IsTerminal, Read, Seek};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Maximum bytes read into memory per stream for a Docker probe.
const MAX_PROBE_OUTPUT: u64 = 1_048_576;

/// Resume requires the container to have the current subscription policy label.
const SUBSCRIPTION_POLICY: &str = "subscription-v1";

/// Clear image-provided credentials and overrides before running an agent CLI.
const SUBSCRIPTION_ENV: &str = r"unset OPENAI_API_KEY CODEX_API_KEY CODEX_ACCESS_TOKEN OPENAI_BASE_URL
unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN ANTHROPIC_BASE_URL CLAUDE_CODE_OAUTH_TOKEN
unset CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 ENABLE_CLAUDEAI_MCP_SERVERS=false
";

/// Stage the initial copy so a retry never picks up a half-copied project.
const PREPARE: &str = r#"if [ ! -d project ]; then
    staging=$(mktemp -d .init.XXXXXX)
    cp -RP /source/. "$staging/"
    mv -T "$staging" project
fi
cd project
"#;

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
    #[error("cannot start docker: {0}")]
    Exec(#[source] io::Error),
    /// The retained container lacks the current subscription policy label.
    #[error("this container predates subscription-only runs; remove it and start a new run")]
    LegacyRun,
    #[error("sandbox input contains a special file: {0}")]
    SpecialFile(PathBuf),
    /// Docker returned malformed metadata or an unexpected ownership label.
    #[error("unexpected Docker run metadata")]
    Metadata,
    #[error("cannot resume a run in state {0}")]
    Resume(String),
}

/// Validated task settings and volume identity shared by login and start.
pub struct Sandbox {
    config: Config,
    volume: String,
}

/// An inspected run whose ownership label matches the expected task.
#[derive(Deserialize)]
pub struct ContainerInfo {
    /// Immutable Docker container ID.
    pub id: String,
    owner: String,
    #[serde(default)]
    isolation: Option<String>,
    /// Provider name recorded when the run started.
    pub agent: String,
    /// Display title recorded when the run started.
    pub title: String,
    /// Docker's lifecycle details.
    pub state: ContainerState,
}

/// Docker lifecycle data used to report task status and decide when to resume.
#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "PascalCase"))]
pub struct ContainerState {
    status: String,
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

impl Sandbox {
    /// Derive volume names from the task and project paths so changing the
    /// project uses separate storage.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace directory cannot be resolved.
    pub fn new(config: Config) -> Result<Self, SandboxError> {
        let workspace_dir = config
            .workspace
            .directory
            .as_deref()
            .map(canonical_path)
            .transpose()?;
        let mut hash = Sha256::new();
        for path in [config.canonical_task_dir()]
            .into_iter()
            .chain(workspace_dir.as_deref())
        {
            hash.update(path.as_os_str().as_encoded_bytes());
            // Delimit paths to distinguish pairs with the same concatenation.
            hash.update([0]);
        }
        let volume = format!("agentbox-{:x}", hash.finalize());
        Ok(Self { config, volume })
    }

    /// Sign in inside a dedicated container without mounting task files.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker cannot start.
    pub fn login(&self) -> Result<(), SandboxError> {
        let mut docker = Command::new("docker");
        docker.args(["run", "--rm", "--init", "--pull=never", "--interactive"]);
        if io::stdin().is_terminal() {
            docker.arg("--tty");
        }
        self.apply_common_options(&mut docker);
        docker.args([
            "--tmpfs=/tmp:nosuid,nodev",
            "--log-driver=none",
            "--workdir=/tmp",
            "--entrypoint=/bin/sh",
            &self.config.image,
            "-ec",
            &format!("{SUBSCRIPTION_ENV}exec \"$@\""),
            "agentbox",
            self.config.agent.name(),
        ]);
        docker.args(self.config.agent.login_args());
        exec_docker(docker)
    }

    /// Start the agent in a background sandbox with the configured workspace.
    ///
    /// # Errors
    ///
    /// Reports mount preparation or Docker startup failures.
    ///
    /// # Panics
    ///
    /// Panics if a validated host workspace has no project directory.
    pub fn start(&self) -> Result<(), SandboxError> {
        let task_dir = self.config.canonical_task_dir();
        let name = container_name(task_dir);
        let title = task_dir.file_name().unwrap_or_default().to_string_lossy();
        let mut docker = Command::new("docker");
        docker.args([
            "run",
            "--detach",
            "--init",
            "--pull=never",
            "--name",
            &name,
            "--label",
            &format!("agentbox.run={name}"),
            &format!("--label=agentbox.agent={}", self.config.agent),
            &format!("--label=agentbox.title={title}"),
            &format!("--label=agentbox.isolation={SUBSCRIPTION_POLICY}"),
            "--tmpfs=/tmp:nosuid,nodev",
            "--env=AGENTBOX_OUT=/workspace/out",
            &format!(
                "--env=AGENTBOX_MODEL={}",
                self.config.model.as_deref().unwrap_or_default()
            ),
            &format!(
                "--env=AGENTBOX_EFFORT={}",
                self.config.effort.as_deref().unwrap_or_default()
            ),
            "--env=IS_SANDBOX=1",
            "--env=GIT_AUTHOR_NAME=Agentbox",
            "--env=GIT_AUTHOR_EMAIL=agentbox@localhost",
            "--env=GIT_COMMITTER_NAME=Agentbox",
            "--env=GIT_COMMITTER_EMAIL=agentbox@localhost",
            "--env=GIT_CONFIG_NOSYSTEM=1",
            "--env=GIT_CONFIG_GLOBAL=/dev/null",
            "--env=GIT_CONFIG_COUNT=3",
            "--env=GIT_CONFIG_KEY_0=safe.directory",
            "--env=GIT_CONFIG_VALUE_0=/workspace/project",
            "--env=GIT_CONFIG_KEY_1=core.hooksPath",
            "--env=GIT_CONFIG_VALUE_1=/dev/null",
            "--env=GIT_CONFIG_KEY_2=commit.gpgSign",
            "--env=GIT_CONFIG_VALUE_2=false",
        ]);
        self.apply_common_options(&mut docker);
        if self.config.devices.kvm {
            docker.arg("--device=/dev/kvm:/dev/kvm:rw");
        }
        let volume = &self.volume;
        let output_dir = &self.config.output_dir;
        let source = mount_source(output_dir)?;
        std::fs::create_dir_all(output_dir).map_err(|source| SandboxError::Output {
            path: output_dir.clone(),
            source,
        })?;
        check_tree(output_dir)?;
        // Keep artifacts visible on the host and recovery state in the volume.
        docker.args([
            "--mount",
            &format!("type=bind,src={source},dst=/workspace/out,bind-recursive=disabled"),
            "--mount",
            &format!("type=volume,src={volume},dst=/workspace,volume-nocopy"),
        ]);
        let prepare = match self.config.workspace.mode {
            WorkspaceMode::Copy => {
                docker.arg("--workdir=/workspace");
                if let Some(directory) = &self.config.workspace.directory {
                    let source = mount(directory, "/source")?;
                    check_tree(directory)?;
                    docker.args(["--mount", &source]);
                    PREPARE
                } else {
                    "mkdir -p project\ncd project\n"
                }
            }
            WorkspaceMode::Host => {
                self.mount_checkout(&mut docker)?;
                ""
            }
        };
        let executable = std::env::current_exe().map_err(SandboxError::Executable)?;
        docker.arg("--mount").arg(mount(&executable, "/agentbox")?);
        for reference in &self.config.workspace.references {
            check_tree(&reference.directory)?;
            docker.arg("--mount").arg(mount(
                &reference.directory,
                &format!("/refs/{}", reference.name),
            )?);
        }
        docker.args([
            "--mount",
            &mount(&self.config.prompt, "/PROMPT.md")?,
            "--entrypoint=/bin/sh",
            &self.config.image,
        ]);
        log::info!("workspace volume: {volume}");
        self.append_start_args(&mut docker, prepare);
        exec_docker(docker)
    }

    /// Configure Docker isolation, resource limits and the agent home.
    fn apply_common_options(&self, docker: &mut Command) {
        self.apply_limits(docker);
        let volume = &self.volume;
        // Share the provider's home volume between login and task containers.
        docker.args([
            "--network=bridge",
            "--env=HOME=/agent-home",
            "--mount",
            &format!(
                "type=volume,src={volume}-{}-subscription,dst=/agent-home,volume-nocopy",
                self.config.agent
            ),
        ]);
        // Clear Docker's injected client proxy settings, which may carry
        // host credentials.
        docker.args([
            "--env=HTTP_PROXY=",
            "--env=http_proxy=",
            "--env=HTTPS_PROXY=",
            "--env=https_proxy=",
            "--env=FTP_PROXY=",
            "--env=ftp_proxy=",
            "--env=ALL_PROXY=",
            "--env=all_proxy=",
            "--env=NO_PROXY=",
            "--env=no_proxy=",
        ]);
        docker.args([
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
        ]);
    }

    /// Translate the configured resource limits into Docker flags.
    fn apply_limits(&self, docker: &mut Command) {
        let limits = &self.config.limits;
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

    /// Share the working tree and Git objects while masking the host config
    /// and hooks.
    ///
    /// # Errors
    ///
    /// Rejects inaccessible paths, special files and invalid mount sources.
    ///
    /// # Panics
    ///
    /// Panics if a validated host workspace has no project directory.
    fn mount_checkout(&self, docker: &mut Command) -> Result<(), SandboxError> {
        let directory = self
            .config
            .workspace
            .directory
            .as_deref()
            .expect("validated host workspace requires a directory");
        let workspace_dir = canonical_path(directory)?;
        check_tree(&workspace_dir)?;
        let root = mount_source(&workspace_dir)?;
        docker.args([
            "--workdir=/workspace/project",
            "--mount",
            &format!("type=bind,src={root},dst=/workspace/project,bind-recursive=disabled"),
            "--mount",
            &format!(
                "type=bind,src={root}/.git,dst=/workspace/project/.git,bind-recursive=disabled"
            ),
            "--mount",
            &mount(Path::new("/dev/null"), "/workspace/project/.git/config")?,
            "--tmpfs=/workspace/project/.git/hooks:ro,nosuid,nodev,noexec",
        ]);
        Ok(())
    }

    /// Prepare the workspace, check subscription mode and exec the supervisor
    /// with its settings followed by the provider arguments.
    fn append_start_args(&self, docker: &mut Command, prepare: &str) {
        let policy = &self.config.recovery;
        let mode = if policy.resume_session {
            SessionMode::Resume
        } else {
            SessionMode::Fresh
        };
        let claude_auth_check = match self.config.agent {
            Agent::Claude => {
                format!("(cd /tmp && claude auth status --json) | /agentbox {CHECK_AUTH_COMMAND}\n")
            }
            Agent::Codex => String::new(),
        };
        docker.args([
            "-ec",
            &format!("{prepare}if [ -f \"$AGENTBOX_OUT/DONE\" ]; then exit 0; fi\n{SUBSCRIPTION_ENV}{claude_auth_check}exec /agentbox {SUPERVISE_COMMAND} \"$@\""),
            "agentbox",
            &policy.attempts.to_string(),
            &policy.timeout_seconds.to_string(),
            mode.as_str(),
            "/PROMPT.md",
        ]);
        docker
            .arg(self.config.agent.name())
            .args(self.config.agent.start_args());
    }
}

impl ContainerInfo {
    /// Inspect the retained container for a task.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker cannot find the run or the ownership label
    /// does not match.
    pub fn inspect_task(task_dir: &Path) -> Result<Self, SandboxError> {
        let name = run_name(task_dir)?;
        Self::inspect(&name, &name)
    }

    /// Check that Docker returned the expected run before using its ID.
    ///
    /// # Errors
    ///
    /// Returns an error if the probe fails or the response does not identify
    /// the expected run.
    pub fn inspect(target: &str, owner: &str) -> Result<Self, SandboxError> {
        // Read just the labels and state the CLI uses to keep the probe small.
        const TEMPLATE: &str = concat!(
            r#"{"id":{{json .Id}},"owner":{{json (index .Config.Labels "agentbox.run")}},"#,
            r#""isolation":{{json (index .Config.Labels "agentbox.isolation")}},"#,
            r#""agent":{{json (index .Config.Labels "agentbox.agent")}},"#,
            r#""title":{{json (index .Config.Labels "agentbox.title")}},"state":{{json .State}}}"#,
        );
        let inspection = probe_docker(&["container", "inspect", "--format", TEMPLATE, target])?;
        if !inspection.status.success() {
            return Err(SandboxError::Docker(
                String::from_utf8_lossy(&inspection.stderr).trim().into(),
            ));
        }
        let info: Self =
            serde_json::from_slice(&inspection.stdout).map_err(|_| SandboxError::Metadata)?;
        if info.id.is_empty() || info.owner != owner {
            return Err(SandboxError::Metadata);
        }
        Ok(info)
    }

    /// Restart this container to continue unfinished work.
    ///
    /// # Errors
    ///
    /// Requires an exited run that still has work and uses the current policy.
    /// Reports Docker startup failures.
    pub fn resume(self) -> Result<(), SandboxError> {
        if !self.state.is_exited() || self.state.phase() == "done" {
            return Err(SandboxError::Resume(self.state.phase().into()));
        }
        if self.isolation.as_deref() != Some(SUBSCRIPTION_POLICY) {
            return Err(SandboxError::LegacyRun);
        }
        self.exec_action(&["start"])
    }

    /// Stop this container.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker cannot start.
    pub fn stop(self) -> Result<(), SandboxError> {
        self.exec_action(&["stop"])
    }

    /// Print captured output and optionally stream new messages.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker cannot start.
    pub fn logs(self, follow: bool) -> Result<(), SandboxError> {
        if follow {
            self.exec_action(&["logs", "--follow"])
        } else {
            self.exec_action(&["logs"])
        }
    }

    /// Replace the CLI process with Docker to operate on this container.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker cannot start.
    fn exec_action(self, args: &[&str]) -> Result<(), SandboxError> {
        let mut docker = Command::new("docker");
        // Use the ID in case the container name has been reused since inspect.
        docker.args(args).arg(self.id);
        exec_docker(docker)
    }
}

impl ContainerState {
    /// Whether Docker has recorded the container exiting.
    pub fn is_exited(&self) -> bool {
        self.status == "exited"
    }

    /// Whether the container is currently running.
    pub fn is_running(&self) -> bool {
        self.status == "running"
    }

    /// Interpret exit codes as task phases, giving Docker's OOM flag priority.
    pub fn phase(&self) -> &str {
        match (self.status.as_str(), self.exit_code) {
            ("exited", _) if self.oom_killed => "out-of-memory",
            ("exited", Some(0)) => "done",
            ("exited", Some(75)) => "incomplete",
            ("exited", Some(76)) => "limited",
            ("exited", Some(77)) => "login-required",
            ("exited", Some(143 | 137)) => "interrupted",
            ("exited", _) => "failed",
            _ => &self.status,
        }
    }
}

/// Identify the run independently of edits to its manifest.
///
/// # Errors
///
/// Returns an error if the task directory cannot be resolved.
pub fn run_name(task_dir: &Path) -> Result<String, SandboxError> {
    Ok(container_name(&canonical_path(task_dir)?))
}

/// Derive a stable Docker name from the canonical task directory, including
/// paths that Docker could not use directly as names.
fn container_name(task_dir: &Path) -> String {
    format!(
        "agentbox-{:x}",
        Sha256::digest(task_dir.as_os_str().as_encoded_bytes())
    )
}

/// Reject special files such as host sockets before sharing a directory.
/// Walk directories without following symlinks.
///
/// # Errors
///
/// Returns an error if an entry cannot be read or is a special file.
fn check_tree(directory: &Path) -> Result<(), SandboxError> {
    let entries = std::fs::read_dir(directory).map_err(|source| SandboxError::Resolve {
        path: directory.into(),
        source,
    })?;
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            check_tree(&entry.path())?;
        } else if !kind.is_file() && !kind.is_symlink() {
            return Err(SandboxError::SpecialFile(entry.path()));
        }
    }
    Ok(())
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

/// Resolve symlinks before giving Docker a host path.
///
/// # Errors
///
/// Reports the original path if it cannot be resolved.
fn canonical_path(path: &Path) -> Result<PathBuf, SandboxError> {
    path.canonicalize().map_err(|source| SandboxError::Resolve {
        path: path.into(),
        source,
    })
}

/// Accept paths that can be inserted directly into Docker's mount CSV.
///
/// # Errors
///
/// Rejects non-UTF-8 paths, quotes, commas and line breaks.
fn mount_source(path: &Path) -> Result<&str, SandboxError> {
    path.to_str()
        .filter(|source_path| !source_path.contains([',', '"', '\n', '\r']))
        .ok_or_else(|| SandboxError::Mount(path.into()))
}

/// Run a one-shot Docker inspection or diagnostic with a wall-clock limit.
///
/// # Errors
///
/// Returns an error if Docker cannot run, exceeds the time or output limit, or
/// cannot be read. The caller interprets the Docker exit status.
pub fn probe_docker(args: &[&str]) -> io::Result<Output> {
    // Keep read-only CLI commands responsive if the Docker daemon stalls.
    const TIMEOUT: Duration = Duration::from_secs(5);
    probe_command(Command::new("docker").args(args), TIMEOUT)
}

/// Capture a command's output and terminate it if it exceeds the timeout.
///
/// # Errors
///
/// Returns an error on timeout or a process or output I/O failure.
fn probe_command(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    // Files let Docker write while we poll for exit, without filling a pipe.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let probe_started_at = Instant::now();
    let status = loop {
        let wait_result = child.try_wait();
        match wait_result {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if let Some(delay) = probe_poll_delay(probe_started_at.elapsed(), timeout) {
                    thread::sleep(delay);
                    continue;
                }
            }
            Err(_) => {}
        }
        let _ = child.kill();
        let _ = child.wait();
        return Err(wait_result
            .err()
            .unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "Docker probe timed out")));
    };
    Ok(Output {
        status,
        stdout: read_probe_output(&mut stdout)?,
        stderr: read_probe_output(&mut stderr)?,
    })
}

/// Wait at most one poll interval or the time left in the probe budget.
fn probe_poll_delay(elapsed: Duration, timeout: Duration) -> Option<Duration> {
    // Poll frequently and cap the final sleep at the time remaining.
    const POLL: Duration = Duration::from_millis(25);
    let remaining = timeout.saturating_sub(elapsed);
    (!remaining.is_zero()).then_some(remaining.min(POLL))
}

/// Read one captured stream up to the Docker probe output limit.
///
/// # Errors
///
/// Returns an error if reading fails or the stream exceeds the limit.
fn read_probe_output(mut stream: impl Read + Seek) -> io::Result<Vec<u8>> {
    stream.rewind()?;
    let mut bytes = Vec::new();
    // Read one extra byte to distinguish an exact fit from oversized output.
    stream.take(MAX_PROBE_OUTPUT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROBE_OUTPUT {
        return Err(io::Error::other("Docker probe output exceeded the limit"));
    }
    Ok(bytes)
}

/// Replace this process so Docker receives terminal signals directly.
///
/// # Errors
///
/// Returns only if Docker cannot start.
fn exec_docker(mut docker: Command) -> Result<(), SandboxError> {
    Err(SandboxError::Exec(docker.exec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_name_uses_sha256_of_task_path() {
        assert_eq!(
            container_name(Path::new("/task")),
            "agentbox-4eca21b357cf3f8ebc5de67275da3f45437a154e90ca86e3b7b89e427ba5ce92"
        );
    }

    #[test]
    fn probe_command_stops_an_unresponsive_process() {
        let error = probe_command(
            Command::new("/bin/sleep").arg("10"),
            Duration::from_millis(20),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn probe_poll_delay_stops_at_deadline() {
        let timeout = Duration::from_secs(1);
        assert_eq!(probe_poll_delay(timeout, timeout), None);
    }

    #[test]
    fn probe_poll_delay_does_not_sleep_past_deadline() {
        let timeout = Duration::from_secs(1);
        let remaining = Duration::from_millis(1);
        assert_eq!(
            probe_poll_delay(Duration::from_millis(999), timeout),
            Some(remaining)
        );
    }

    #[test]
    fn read_probe_output_accepts_exact_limit() {
        const ONE_MIB: usize = 1024 * 1024;
        let bytes = vec![b'x'; ONE_MIB];
        assert_eq!(read_probe_output(io::Cursor::new(&bytes)).unwrap(), bytes);
    }
}
