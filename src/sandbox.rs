//! Build an offline Docker shell for inspecting job inputs.

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use crate::config::CheckedJob;

/// A job input could not be represented as a Docker bind mount.
#[derive(Debug, Error)]
pub(super) enum Error {
    #[error("cannot resolve {0}: {1}")]
    Resolve(PathBuf, #[source] io::Error),
    #[error("Docker mount requires a UTF-8 path without commas, quotes or line breaks: {0:?}")]
    Mount(PathBuf),
}

/// Where the shell works on the project.
#[derive(Clone, Copy)]
pub(super) enum Mode<'a> {
    /// Inspect the original read-only bind mount.
    ReadOnly,
    /// Copy the project into temporary memory.
    Copy,
    /// Store a copy in a volume specific to this job directory.
    Persist(&'a Path),
}

/// Build a shell command with read-only host inputs.
///
/// # Errors
///
/// Returns an error if either input cannot be resolved or encoded.
pub(super) fn shell(job: &CheckedJob, mode: Mode<'_>) -> Result<Command, Error> {
    let mut docker = Command::new("docker");
    docker.args(["run", "--rm", "--pull=never", "--interactive"]);
    if io::stdin().is_terminal() {
        docker.arg("--tty");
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

    let project = match mode {
        Mode::ReadOnly => "/workspace",
        Mode::Copy => {
            docker.arg("--tmpfs=/workspace:exec,nosuid,nodev");
            "/source"
        }
        Mode::Persist(dir) => {
            let name = volume_name(dir, &job.workspace)?;
            eprintln!("workspace volume: {name}");
            docker.arg("--mount").arg(format!(
                "type=volume,src={name},dst=/workspace,volume-nocopy"
            ));
            "/source"
        }
    };
    for (name, path) in &job.references {
        docker
            .arg("--mount")
            .arg(mount(path, &format!("/refs/{name}"))?);
    }
    docker.args([
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--workdir=/workspace",
        "--mount",
        &mount(&job.workspace, project)?,
        "--mount",
        &mount(&job.prompt, "/PROMPT.md")?,
        "--entrypoint=/bin/sh",
        &job.image,
    ]);
    match mode {
        Mode::ReadOnly => {}
        Mode::Copy => {
            docker.args(["-c", "cp -RP /source/. /workspace/ && exec /bin/sh"]);
        }
        Mode::Persist(_) => {
            // Publish the copy only after it succeeds. An interrupted copy is never resumed.
            docker.args([
                "-ec",
                r#"if [ ! -d project ]; then
    staging=$(mktemp -d .init.XXXXXX)
    cp -RP /source/. "$staging/"
    mv -T "$staging" project
fi
cd project
exec /bin/sh"#,
            ]);
        }
    }
    Ok(docker)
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
