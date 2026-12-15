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

/// Build a shell command with only the workspace and prompt mounted.
///
/// # Errors
///
/// Returns an error if either input cannot be resolved or encoded.
pub(super) fn shell(paths: &Paths) -> Result<Command, Error> {
    let mut docker = Command::new("docker");
    docker.args(["run", "--rm", "--pull=never", "--interactive"]);
    if io::stdin().is_terminal() {
        docker.arg("--tty");
    }
    docker.args([
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--workdir=/workspace",
        "--mount",
        &mount(&paths.workspace, "/workspace")?,
        "--mount",
        &mount(&paths.prompt, "/PROMPT.md")?,
        "alpine:3.23",
        "/bin/sh",
    ]);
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
