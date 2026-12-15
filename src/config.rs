//! Validate a job without starting an agent or modifying its workspace.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    agent: String,
    workspace: Workspace,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Workspace {
    path: PathBuf,
}

#[derive(Debug, Error)]
pub(super) enum Error {
    #[error("cannot read {0}: {1}")]
    Read(PathBuf, #[source] io::Error),
    #[error("invalid {0}: {1}")]
    Parse(PathBuf, #[source] toml::de::Error),
    #[error("expected agent to be 'claude' or 'codex', got {0:?}")]
    Agent(String),
    #[error("workspace.path must not be empty")]
    EmptyPath,
    #[error("cannot expand '~' without a home directory")]
    NoHome,
    #[error("workspace is not an accessible directory: {0}")]
    Workspace(PathBuf),
    #[error("prompt is not an accessible file: {0}")]
    Prompt(PathBuf),
}

/// Paths checked against the job manifest.
pub(super) struct Paths {
    /// Project directory resolved relative to the job.
    pub workspace: PathBuf,
    /// Task instructions in the job directory.
    pub prompt: PathBuf,
}

/// Check the manifest and required paths relative to the job directory.
///
/// # Errors
///
/// Returns an error for an unreadable or invalid manifest, an unresolved
/// workspace directory or a missing prompt file.
pub(super) fn check(dir: &Path) -> Result<Paths, Error> {
    let manifest = dir.join("job.toml");
    let text = fs::read_to_string(&manifest).map_err(|e| Error::Read(manifest.clone(), e))?;
    let job: Job = toml::from_str(&text).map_err(|e| Error::Parse(manifest, e))?;
    if !matches!(job.agent.as_str(), "claude" | "codex") {
        return Err(Error::Agent(job.agent));
    }

    let path = job.workspace.path;
    if path.as_os_str().is_empty() {
        return Err(Error::EmptyPath);
    }
    let workspace = match path.strip_prefix("~") {
        Ok(rest) => env::home_dir().ok_or(Error::NoHome)?.join(rest),
        Err(_) => dir.join(path),
    };
    if !workspace.is_dir() {
        return Err(Error::Workspace(workspace));
    }

    let prompt = dir.join("PROMPT.md");
    if !prompt.is_file() {
        return Err(Error::Prompt(prompt));
    }
    Ok(Paths { workspace, prompt })
}
