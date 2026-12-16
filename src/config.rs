//! Validate a job without starting an agent or modifying its workspace.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    agent: String,
    image: Option<String>,
    #[serde(default)]
    hosted: bool,
    workspace: Workspace,
    recovery: Option<Recovery>,
    #[serde(default)]
    limits: Limits,
}

/// Bounded retries for a background job.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    /// Maximum invocations per start or manual resume.
    pub attempts: NonZeroU16,
    /// Wall-clock budget for each individual invocation.
    pub timeout_seconds: NonZeroU32,
    /// Continue the recorded provider conversation when available.
    #[serde(default)]
    pub resume_session: bool,
}

/// Optional Docker resource limits for a job.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Physical memory allowance in GiB.
    pub memory_gib: Option<NonZeroU16>,
    /// Additional swap space in GiB.
    pub swap_gib: Option<u16>,
    /// CPU quota in whole cores.
    pub cpus: Option<NonZeroU16>,
    /// Maximum number of tasks, including threads.
    pub pids: Option<NonZeroU32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Workspace {
    path: PathBuf,
    #[serde(default)]
    references: BTreeMap<String, PathBuf>,
}

/// Job manifest and workspace validation errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("invalid {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("expected agent to be 'claude' or 'codex', got {0:?}")]
    Agent(String),
    #[error("image must be a nonempty Docker image name without whitespace or a leading dash")]
    Image,
    #[error("invalid reference name {0:?}, use letters, digits, hyphens or underscores")]
    Name(String),
    #[error("reference {0:?} is not an accessible directory: {1}")]
    Reference(String, PathBuf),
    #[error("limits.swap_gib requires limits.memory_gib")]
    SwapWithoutMemory,
    #[error("workspace.path must not be empty")]
    EmptyPath,
    #[error("cannot expand '~' without a home directory")]
    NoHome,
    #[error("workspace is not an accessible directory: {0}")]
    Workspace(PathBuf),
    #[error("prompt is not an accessible file: {0}")]
    Prompt(PathBuf),
}

/// Validated inputs for a sandbox.
pub struct CheckedJob {
    /// Agent CLI selected for this job.
    pub agent: String,
    /// Allow the agent to use the network and its own provider login.
    pub hosted: bool,
    /// Local image containing the job's tools.
    pub image: String,
    /// Named directories mounted read-only under /refs.
    pub references: BTreeMap<String, PathBuf>,
    /// Project directory resolved relative to the job.
    pub workspace: PathBuf,
    /// Task instructions in the job directory.
    pub prompt: PathBuf,
    /// Optional session supervisor settings.
    pub recovery: Option<Recovery>,
    /// Resource limits for all shell modes.
    pub limits: Limits,
}

/// Check the manifest and required paths relative to the job directory.
///
/// # Errors
///
/// Returns an error for an unreadable or invalid manifest, an unresolved
/// workspace directory or a missing prompt file.
pub fn check(dir: &Path) -> Result<CheckedJob, ConfigError> {
    let manifest = dir.join("job.toml");
    let text = fs::read_to_string(&manifest).map_err(|source| ConfigError::Read {
        path: manifest.clone(),
        source,
    })?;
    let job: Job = toml::from_str(&text).map_err(|source| ConfigError::Parse {
        path: manifest,
        source,
    })?;
    if !matches!(job.agent.as_str(), "claude" | "codex") {
        return Err(ConfigError::Agent(job.agent));
    }

    if job.limits.swap_gib.is_some() && job.limits.memory_gib.is_none() {
        return Err(ConfigError::SwapWithoutMemory);
    }

    let image = job.image.unwrap_or_else(|| "alpine:3.23".into());
    if image.is_empty()
        || image.starts_with('-')
        || image.contains(char::is_whitespace)
        || image.contains(char::is_control)
    {
        return Err(ConfigError::Image);
    }

    let mut references = job.workspace.references;
    resolve_references(dir, &mut references)?;

    let path = job.workspace.path;
    if path.as_os_str().is_empty() {
        return Err(ConfigError::EmptyPath);
    }
    let workspace = resolve(dir, &path)?;
    if !workspace.is_dir() {
        return Err(ConfigError::Workspace(workspace));
    }

    let prompt = dir.join("PROMPT.md");
    if !prompt.is_file() {
        return Err(ConfigError::Prompt(prompt));
    }
    Ok(CheckedJob {
        agent: job.agent,
        hosted: job.hosted,
        image,
        references,
        workspace,
        prompt,
        recovery: job.recovery,
        limits: job.limits,
    })
}

/// Resolve reference directories and reject invalid mount names or paths.
fn resolve_references(
    dir: &Path,
    references: &mut BTreeMap<String, PathBuf>,
) -> Result<(), ConfigError> {
    for (name, path) in references {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(ConfigError::Name(name.clone()));
        }
        if !path.as_os_str().is_empty() {
            *path = resolve(dir, path)?;
        }
        if !path.is_dir() {
            return Err(ConfigError::Reference(name.clone(), path.clone()));
        }
    }
    Ok(())
}

/// Resolve a manifest path against the job directory.
///
/// # Errors
///
/// Returns an error if the home directory cannot be found for a tilde path.
fn resolve(dir: &Path, path: &Path) -> Result<PathBuf, ConfigError> {
    match path.strip_prefix("~") {
        Ok(rest) => Ok(env::home_dir().ok_or(ConfigError::NoHome)?.join(rest)),
        Err(_) => Ok(dir.join(path)),
    }
}
