//! Build an offline Docker shell for inspecting job inputs.

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use crate::config::Paths;

/// A job input could not be represented as a Docker bind mount.
#[derive(Debug, Error)]
pub(super) enum Error {
    #[error("cannot resolve {0}: {1}")]
    Resolve(PathBuf, #[source] io::Error),
    #[error("Docker mount requires a UTF-8 path without commas, quotes or line breaks: {0:?}")]
    Mount(PathBuf),
}

/// Build a shell with read-only inputs and an optional temporary project copy.
///
/// # Errors
///
/// Returns an error if either input cannot be resolved or encoded.
pub(super) fn shell(paths: &Paths, copy: bool) -> Result<Command, Error> {
    let mut docker = Command::new("docker");
    docker.args(["run", "--rm", "--pull=never", "--interactive"]);
    if io::stdin().is_terminal() {
        docker.arg("--tty");
    }
    let project = if copy {
        docker.arg("--tmpfs=/workspace:exec,nosuid,nodev");
        "/source"
    } else {
        "/workspace"
    };
    docker.args([
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--workdir=/workspace",
        "--mount",
        &mount(&paths.workspace, project)?,
        "--mount",
        &mount(&paths.prompt, "/PROMPT.md")?,
        "alpine:3.23",
        "/bin/sh",
    ]);
    if copy {
        // Only start the interactive shell once the entire project is copied.
        docker.args(["-c", "cp -RP /source/. /workspace/ && exec /bin/sh"]);
    }
    Ok(docker)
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
