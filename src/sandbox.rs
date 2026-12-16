//! Build Docker commands for interactive shells and background jobs.

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use crate::config::CheckedJob;

/// A job input or Docker operation failed.
#[derive(Debug, Error)]
pub enum Error {
    #[error("cannot locate agentbox executable: {0}")]
    Executable(#[source] io::Error),
    #[error("cannot resolve {0}: {1}")]
    Resolve(PathBuf, #[source] io::Error),
    #[error("Docker mount requires a UTF-8 path without commas, quotes or line breaks: {0:?}")]
    Mount(PathBuf),
    #[error("cannot inspect job: {0}")]
    Inspect(#[from] io::Error),
    #[error("docker inspect failed: {0}")]
    Docker(String),
    #[error("unexpected Docker job metadata")]
    Metadata,
    #[error("cannot resume a job in state {0}")]
    Resume(String),
    #[error("login requires hosted = true in job.toml")]
    Offline,
}

/// Where the shell works on the project.
#[derive(Clone, Copy)]
pub enum Mode {
    /// Inspect the original read-only bind mount.
    ReadOnly,
    /// Copy the project into temporary memory.
    Copy,
    /// Store a copy in a volume specific to this job directory.
    Persist,
    /// Authenticate the selected CLI without mounting any job files.
    Login,
    /// Run one agent in the background with a persistent project.
    Start,
}

/// Configure Docker isolation, resource limits and the agent home.
///
/// # Errors
///
/// Returns an error if either input cannot be resolved or encoded.
fn container(dir: &Path, job: &CheckedJob, mode: Mode) -> Result<Command, Error> {
    let mut docker = Command::new("docker");
    if let Mode::Start = mode {
        let name = job_name(dir)?;
        docker.args([
            "run",
            "--detach",
            "--init",
            "--pull=never",
            "--name",
            &name,
            "--label",
            &format!("agentbox.job={name}"),
            &format!("--label=agentbox.agent={}", job.agent),
            &format!(
                "--label=agentbox.title={}",
                dir.canonicalize()?
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ),
            "--tmpfs=/tmp:nosuid,nodev",
            "--env=AGENTBOX_OUT=/workspace/out",
        ]);
    } else {
        docker.args(["run", "--rm", "--pull=never", "--interactive"]);
        if io::stdin().is_terminal() {
            docker.arg("--tty");
        }
    }
    if let Some(memory) = job.limits.memory_gib {
        // Docker counts RAM and swap together for --memory-swap.
        let total = u32::from(memory.get()) + u32::from(job.limits.swap_gib.unwrap_or(0));
        docker
            .arg(format!("--memory={memory}g"))
            .arg(format!("--memory-swap={total}g"));
    }
    if let Some(cpus) = job.limits.cpus {
        docker.arg(format!("--cpus={cpus}"));
    }
    if let Some(pids) = job.limits.pids {
        docker.arg(format!("--pids-limit={pids}"));
    }

    match mode {
        Mode::Login | Mode::Start if job.hosted => {
            let volume = volume_name(dir, &job.workspace)?;
            docker.args([
                "--network=bridge",
                "--env=HOME=/agent-home",
                "--mount",
                &format!(
                    "type=volume,src={volume}-{}-home,dst=/agent-home,volume-nocopy",
                    job.agent
                ),
            ]);
        }
        Mode::Login => return Err(Error::Offline),
        Mode::Start => {
            docker.args(["--env=HOME=/workspace/home", "--network=none"]);
        }
        Mode::ReadOnly | Mode::Copy | Mode::Persist => {
            docker.arg("--network=none");
        }
    }
    docker.args([
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
    ]);
    Ok(docker)
}

/// Mount the inputs needed by this command and select its entry point.
///
/// # Errors
///
/// Returns an error if Docker cannot represent a job path or login is offline.
pub fn run(dir: &Path, job: &CheckedJob, mode: Mode) -> Result<Command, Error> {
    let mut docker = container(dir, job, mode)?;
    let project = match mode {
        Mode::Login => {
            docker.args([
                "--tmpfs=/tmp:nosuid,nodev",
                "--log-driver=none",
                "--workdir=/tmp",
                &format!("--entrypoint={}", job.agent),
                &job.image,
            ]);
            if job.agent == "claude" {
                docker.args(["auth", "login"]);
            } else {
                docker.args(["login", "--device-auth"]);
            }
            return Ok(docker);
        }
        Mode::ReadOnly => "/workspace",
        Mode::Copy => {
            docker.arg("--tmpfs=/workspace:exec,nosuid,nodev");
            "/source"
        }
        Mode::Persist | Mode::Start => {
            let name = volume_name(dir, &job.workspace)?;
            eprintln!("workspace volume: {name}");
            docker.arg("--mount").arg(format!(
                "type=volume,src={name},dst=/workspace,volume-nocopy"
            ));
            "/source"
        }
    };
    if matches!(mode, Mode::Start) && job.recovery.is_some() {
        let executable = std::env::current_exe().map_err(Error::Executable)?;
        docker.arg("--mount").arg(mount(&executable, "/agentbox")?);
    }
    for (name, path) in &job.references {
        docker
            .arg("--mount")
            .arg(mount(path, &format!("/refs/{name}"))?);
    }
    docker.args([
        "--workdir=/workspace",
        "--mount",
        &mount(&job.workspace, project)?,
        "--mount",
        &mount(&job.prompt, "/PROMPT.md")?,
        "--entrypoint=/bin/sh",
        &job.image,
    ]);
    match mode {
        Mode::ReadOnly | Mode::Login => {}
        Mode::Copy => {
            docker.args(["-c", "cp -RP /source/. /workspace/ && exec /bin/sh"]);
        }
        Mode::Persist => {
            docker.args(["-ec", &format!("{PREPARE}\nexec /bin/sh")]);
        }
        Mode::Start => start_command(&mut docker, job),
    }
    Ok(docker)
}

/// Select the provider command and optionally supervise it.
fn start_command(docker: &mut Command, job: &CheckedJob) {
    if let Some(policy) = &job.recovery {
        docker.args([
            "-ec",
            &format!("{PREPARE}\nexec /agentbox __run \"$@\""),
            "agentbox",
            &policy.attempts.to_string(),
            &policy.timeout_seconds.to_string(),
            if policy.resume_session {
                "resume"
            } else {
                "fresh"
            },
            "/PROMPT.md",
        ]);
    } else {
        docker.args(["-ec", &format!("{PREPARE}\n{RUN}"), "agentbox"]);
    }
    if job.agent == "claude" {
        docker.args([
            "claude",
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
        ]);
    } else {
        docker.args(["codex", "exec", "--json", "-"]);
    }
}

/// Publish the project only when the entire copy succeeds.
const PREPARE: &str = r#"if [ ! -d project ]; then
    staging=$(mktemp -d .init.XXXXXX)
    cp -RP /source/. "$staging/"
    mv -T "$staging" project
fi
cd project"#;

/// Keep prompt text out of shell syntax. Exit 75 means a clean but unfinished turn.
const RUN: &str = r#"mkdir -p "$HOME" "$AGENTBOX_OUT"
if [ -f "$AGENTBOX_OUT/DONE" ]; then exit 0; fi
"$@" < /PROMPT.md || exit 1
if [ ! -f "$AGENTBOX_OUT/DONE" ]; then exit 75; fi"#;

/// Identify the job independently of edits to its manifest.
///
/// # Errors
///
/// Returns an error if the job directory cannot be resolved.
pub fn job_name(dir: &Path) -> Result<String, Error> {
    let path = dir
        .canonicalize()
        .map_err(|e| Error::Resolve(dir.into(), e))?;
    Ok(format!(
        "agentbox-{}",
        blake3::hash(path.as_os_str().as_encoded_bytes())
    ))
}

/// Derive a stable volume name from the canonical job and source paths.
///
/// # Errors
///
/// Returns an error if either path cannot be resolved.
fn volume_name(job: &Path, source: &Path) -> Result<String, Error> {
    let mut hash = blake3::Hasher::new();
    for path in [job, source] {
        let absolute = path
            .canonicalize()
            .map_err(|e| Error::Resolve(path.into(), e))?;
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
fn mount(path: &Path, target: &str) -> Result<String, Error> {
    let source = path
        .canonicalize()
        .map_err(|e| Error::Resolve(path.into(), e))?;
    // Docker parses --mount as CSV even when no shell is involved.
    let Some(value) = source
        .to_str()
        .filter(|s| !s.contains([',', '"', '\n', '\r']))
    else {
        return Err(Error::Mount(source));
    };
    Ok(format!(
        "type=bind,src={value},dst={target},readonly,bind-recursive=disabled"
    ))
}

/// Operations on an existing job container.
#[derive(Clone, Copy)]
pub enum Action {
    /// Print the current phase and container ID.
    Status,
    /// Restart an unfinished job.
    Resume,
    /// Stop the running job.
    Stop,
    /// Print retained logs.
    Logs,
    /// Print retained logs and stream new output.
    Follow,
}

/// Inspect the retained container and operate on its immutable ID.
///
/// # Errors
///
/// Returns an error if Docker cannot find the job, the ownership label
/// does not match, or the current state does not permit resuming.
pub fn manage(dir: &Path, action: Action) -> Result<Option<Command>, Error> {
    let name = job_name(dir)?;
    let info = Command::new("docker")
        .args(["container", "inspect", "--format",
            r#"{{.Id}} {{index .Config.Labels "agentbox.job"}} {{.State.Status}} {{.State.ExitCode}} {{.State.OOMKilled}} {{.State.StartedAt}} {{.State.FinishedAt}}"#, &name])
        .output()?;
    if !info.status.success() {
        return Err(Error::Docker(
            String::from_utf8_lossy(&info.stderr).trim().into(),
        ));
    }
    let text = String::from_utf8_lossy(&info.stdout);
    let fields: Vec<_> = text.split_whitespace().collect();
    let [id, owner, state, code, oom, started, finished] = fields.as_slice() else {
        return Err(Error::Metadata);
    };
    if *owner != name {
        return Err(Error::Metadata);
    }
    let status = phase(state, code.parse().ok(), *oom == "true");
    let mut docker = Command::new("docker");
    match action {
        Action::Status => {
            if *state == "exited" {
                println!("{status} (exit {code})  started {started}  finished {finished}");
            } else {
                println!("{status}  started {started}");
            }
            println!("container {id}");
            return Ok(None);
        }
        Action::Resume if *state != "exited" || status == "done" => {
            return Err(Error::Resume(status.into()));
        }
        Action::Resume => docker.arg("start"),
        Action::Stop => docker.arg("stop"),
        Action::Logs => docker.arg("logs"),
        Action::Follow => docker.args(["logs", "--follow"]),
    };
    docker.arg(id);
    Ok(Some(docker))
}

/// Report the same job phase in the CLI and the dashboard.
pub fn phase(state: &str, code: Option<u64>, oom: bool) -> &str {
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
