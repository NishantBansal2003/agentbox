//! Validate a run without starting an agent or modifying its workspace.

use crate::agent::Agent;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};

/// Raw TOML values before resolving paths or validating Docker inputs.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    // Keep the supplied name for the diagnostic when the provider is unknown.
    agent: String,
    image: Option<String>,
    workspace: Workspace,
    recovery: Option<Recovery>,
    #[serde(default)]
    limits: Limits,
}

/// Bounded retries for a background run.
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

/// Optional Docker resource limits for a run.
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
    mode: WorkspaceMode,
    #[serde(default)]
    references: BTreeMap<String, PathBuf>,
}

/// Where an agent's project changes are saved.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceMode {
    /// Edit a copy in the run's Docker volume.
    #[default]
    Copy,
    /// Edit the explicitly selected host checkout.
    Host,
}

/// Run manifest and workspace validation errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("invalid {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("expected agent to be {choices}, got {0:?}", choices = Agent::choices())]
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
    #[error(
        "workspace.mode = 'host' requires a standalone Git checkout with .git/config and .git/hooks: {0}"
    )]
    HostCheckout(PathBuf),
    #[error("reference {0:?} overlaps the writable host checkout")]
    HostReference(String),
    #[error("prompt is not an accessible file: {0}")]
    Prompt(PathBuf),
    #[error("out must be a separate directory outside the project and references")]
    Output,
}

/// A named read-only directory resolved from the run manifest.
pub struct Reference {
    /// Mount name under `/refs`.
    pub name: String,
    /// Host directory to mount.
    pub path: PathBuf,
}

/// Validated inputs for a sandbox.
pub struct Config {
    /// Agent CLI selected for this run.
    pub agent: Agent,
    /// Local image containing the run's tools.
    pub image: String,
    /// Named directories in mount name order.
    pub references: Vec<Reference>,
    /// Project directory resolved relative to the run.
    pub workspace: PathBuf,
    /// Whether work is saved to the host checkout or an isolated copy.
    pub workspace_mode: WorkspaceMode,
    /// Task instructions in the run directory.
    pub prompt: PathBuf,
    /// Host output directory for the run.
    pub output: PathBuf,
    /// Optional session supervisor settings.
    pub recovery: Option<Recovery>,
    /// Resource limits for the sandbox.
    pub limits: Limits,
}

/// Check the manifest and required paths relative to the run directory.
///
/// # Errors
///
/// Returns an error for an unreadable or invalid manifest, an unresolved
/// workspace directory or a missing prompt file.
pub fn check(dir: &Path) -> Result<Config, ConfigError> {
    let manifest = dir.join("run.toml");
    let text = fs::read_to_string(&manifest).map_err(|source| ConfigError::Read {
        path: manifest.clone(),
        source,
    })?;
    let config: Manifest = toml::from_str(&text).map_err(|source| ConfigError::Parse {
        path: manifest,
        source,
    })?;
    let agent = Agent::parse(&config.agent).ok_or(ConfigError::Agent(config.agent))?;

    // Docker's swap limit is a total for RAM plus swap, so we need the RAM limit too.
    if config.limits.swap_gib.is_some() && config.limits.memory_gib.is_none() {
        return Err(ConfigError::SwapWithoutMemory);
    }

    let image = config.image.unwrap_or_else(|| "alpine:3.23".into());
    // A leading dash can make Docker interpret the image argument as an option.
    if image.is_empty()
        || image.starts_with('-')
        || image.contains(char::is_whitespace)
        || image.contains(char::is_control)
    {
        return Err(ConfigError::Image);
    }

    let references = resolve_references(dir, config.workspace.references)?;

    let path = config.workspace.path;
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
    let output = output_directory(dir, &workspace, &references, &prompt)?;
    if matches!(config.workspace.mode, WorkspaceMode::Host) {
        validate_host_checkout(&workspace, &references)?;
    }
    Ok(Config {
        output,
        agent,
        image,
        references,
        workspace,
        workspace_mode: config.workspace.mode,
        prompt,
        recovery: config.recovery,
        limits: config.limits,
    })
}

/// Keep Git metadata and read-only references inside their intended mount boundaries.
///
/// # Errors
///
/// Returns an error for a linked or incomplete checkout, unresolved paths or overlapping references.
fn validate_host_checkout(workspace: &Path, references: &[Reference]) -> Result<(), ConfigError> {
    let git = workspace.join(".git");
    if !fs::symlink_metadata(&git).is_ok_and(|meta| meta.is_dir())
        || !fs::symlink_metadata(git.join("config")).is_ok_and(|meta| meta.is_file())
        || !fs::symlink_metadata(git.join("hooks")).is_ok_and(|meta| meta.is_dir())
    {
        return Err(ConfigError::HostCheckout(workspace.into()));
    }
    let workspace = canonical_path(workspace)?;
    for reference in references {
        let path = canonical_path(&reference.path)?;
        if path.starts_with(&workspace) || workspace.starts_with(&path) {
            return Err(ConfigError::HostReference(reference.name.clone()));
        }
    }
    Ok(())
}

/// Resolve a path before checking mount overlap.
///
/// # Errors
///
/// Returns an error if the path cannot be resolved.
fn canonical_path(path: &Path) -> Result<PathBuf, ConfigError> {
    path.canonicalize().map_err(|source| ConfigError::Read {
        path: path.into(),
        source,
    })
}

/// Reject redirected output and overlap with read-only inputs before writing.
///
/// # Errors
///
/// Returns an error if paths cannot be resolved or the output is unsafe.
fn output_directory(
    dir: &Path,
    workspace: &Path,
    references: &[Reference],
    prompt: &Path,
) -> Result<PathBuf, ConfigError> {
    // Resolve the parent because the output directory may not exist until startup.
    let out = canonical_path(dir)?.join("out");
    if out.is_symlink() || (out.exists() && !out.is_dir()) {
        return Err(ConfigError::Output);
    }
    for path in [workspace, prompt]
        .into_iter()
        .chain(references.iter().map(|reference| reference.path.as_path()))
    {
        let input = canonical_path(path)?;
        // Either nesting direction exposes part of a read-only input through the writable mount.
        if out.starts_with(&input) || input.starts_with(&out) {
            return Err(ConfigError::Output);
        }
    }
    Ok(out)
}

/// Resolve reference directories relative to the run directory.
///
/// # Errors
///
/// Returns an error for an invalid mount name or an inaccessible directory.
fn resolve_references(
    dir: &Path,
    references: BTreeMap<String, PathBuf>,
) -> Result<Vec<Reference>, ConfigError> {
    // Walk the map in sorted name order so diagnostics and Docker mount arguments stay deterministic.
    let mut resolved = Vec::with_capacity(references.len());
    for (name, path) in references {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(ConfigError::Name(name));
        }
        if path.as_os_str().is_empty() {
            return Err(ConfigError::Reference(name, path));
        }
        let path = resolve(dir, &path)?;
        if !path.is_dir() {
            return Err(ConfigError::Reference(name, path));
        }
        resolved.push(Reference { name, path });
    }
    Ok(resolved)
}

/// Resolve a manifest path against the run directory.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    const VALID: &str = "agent = 'claude'\n[workspace]\npath = 'project'";

    fn run_dir() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("project")).unwrap();
        fs::write(dir.path().join("PROMPT.md"), "Run the tests.").unwrap();
        dir
    }

    fn check_manifest(dir: &Path, manifest: &str) -> Result<Config, ConfigError> {
        fs::write(dir.join("run.toml"), manifest).unwrap();
        check(dir)
    }

    fn rejected(dir: &Path, manifest: &str) -> ConfigError {
        check_manifest(dir, manifest)
            .err()
            .expect("the test manifest must be rejected")
    }

    fn assert_parse_error(dir: &Path, manifest: &str, reason: &str) {
        let error = rejected(dir, manifest);
        assert!(
            matches!(&error, ConfigError::Parse { path, .. } if path == &dir.join("run.toml")),
            "{manifest:?}: {error}"
        );
        assert!(error.to_string().contains(reason), "{manifest:?}: {error}");
    }

    #[test]
    fn check_relative_workspace_path() {
        let run = run_dir();
        let dir = run.path();
        assert_eq!(
            check_manifest(dir, VALID).unwrap().workspace,
            dir.join("project")
        );
    }

    #[test]
    fn check_absolute_workspace_path() {
        let run = run_dir();
        let project = run.path().join("project");
        let absolute = format!("agent = 'claude'\nworkspace.path = '{}'", project.display());
        assert_eq!(
            check_manifest(run.path(), &absolute).unwrap().workspace,
            project
        );
    }

    #[test]
    fn check_truncated_manifest() {
        let run = run_dir();
        assert_parse_error(run.path(), "agent = ", "expected literal string");
    }

    #[test]
    fn check_missing_manifest_fields() {
        let run = run_dir();
        for (manifest, reason) in [
            ("workspace.path = '.'", "missing field `agent`"),
            ("agent = 'claude'", "missing field `workspace`"),
            ("agent = 'claude'\n[workspace]", "missing field `path`"),
        ] {
            assert_parse_error(run.path(), manifest, reason);
        }
    }

    #[test]
    fn check_unknown_manifest_fields() {
        let run = run_dir();
        for manifest in [
            format!("extra = true\n{VALID}"),
            format!("{VALID}\nextra = true"),
            format!("{VALID}\n[limits]\nextra = 1"),
            format!("{VALID}\n[recovery]\nattempts = 1\ntimeout_seconds = 5\nextra = true"),
        ] {
            assert_parse_error(run.path(), &manifest, "unknown field `extra`");
        }
    }

    #[test]
    fn check_unknown_agent() {
        let run = run_dir();
        let error = rejected(run.path(), "agent = 'other'\nworkspace.path = '.'");
        assert_eq!(
            error.to_string(),
            "expected agent to be 'claude' or 'codex', got \"other\""
        );
    }

    #[test]
    fn check_empty_workspace_path() {
        let run = run_dir();
        let error = rejected(run.path(), "agent = 'codex'\nworkspace.path = ''");
        assert!(matches!(error, ConfigError::EmptyPath));
    }

    #[test]
    fn check_workspace_is_not_a_directory() {
        let run = run_dir();
        let dir = run.path();
        for path in ["absent", "PROMPT.md"] {
            let error = rejected(dir, &VALID.replace("project", path));
            assert!(
                matches!(&error, ConfigError::Workspace(found) if found == &dir.join(path)),
                "{path:?}: {error}"
            );
        }
    }

    #[test]
    fn check_missing_prompt() {
        let run = run_dir();
        let prompt = run.path().join("PROMPT.md");
        fs::remove_file(&prompt).unwrap();
        assert!(
            matches!(rejected(run.path(), VALID), ConfigError::Prompt(found) if found == prompt)
        );
    }

    #[test]
    fn check_prompt_is_a_directory() {
        let run = run_dir();
        let prompt = run.path().join("PROMPT.md");
        fs::remove_file(&prompt).unwrap();
        fs::create_dir(&prompt).unwrap();
        assert!(
            matches!(rejected(run.path(), VALID), ConfigError::Prompt(found) if found == prompt)
        );
    }

    #[test]
    fn check_invalid_limits() {
        let run = run_dir();
        let dir = run.path();
        for limits in [
            "cpus = 0",
            "cpus = 1.5",
            "pids = 0",
            "memory_gib = 0",
            "memory_gib = 1\nswap_gib = -1",
        ] {
            let error = rejected(dir, &format!("{VALID}\n[limits]\n{limits}"));
            assert!(
                matches!(error, ConfigError::Parse { .. }),
                "{limits:?}: {error}"
            );
        }
    }

    #[test]
    fn check_swap_without_memory() {
        let run = run_dir();
        let error = rejected(run.path(), &format!("{VALID}\n[limits]\nswap_gib = 0"));
        assert!(matches!(error, ConfigError::SwapWithoutMemory));
    }

    #[test]
    fn check_invalid_recovery_bounds() {
        let run = run_dir();
        for (attempts, timeout) in [(0, 5), (1, 0)] {
            let manifest =
                format!("{VALID}\n[recovery]\nattempts = {attempts}\ntimeout_seconds = {timeout}");
            let error = rejected(run.path(), &manifest);
            assert!(
                matches!(error, ConfigError::Parse { .. }),
                "{manifest:?}: {error}"
            );
        }
    }

    #[test]
    fn check_invalid_images() {
        let run = run_dir();
        let dir = run.path();
        for image in ["", "--privileged", "a b", r"a\u007f"] {
            let error = rejected(dir, &format!("image = \"{image}\"\n{VALID}"));
            assert!(matches!(error, ConfigError::Image), "{image:?}: {error}");
        }
    }

    #[test]
    fn check_invalid_reference_names() {
        let run = run_dir();
        for name in ["", "../project", "a,b", "docs/x"] {
            let error = rejected(run.path(), &format!("{VALID}\nreferences.'{name}' = '.'"));
            assert!(
                matches!(&error, ConfigError::Name(found) if found == name),
                "{name:?}: {error}"
            );
        }
    }

    #[test]
    fn check_invalid_reference_paths() {
        let run = run_dir();
        let dir = run.path();
        for (path, expected) in [
            ("", PathBuf::new()),
            ("missing", dir.join("missing")),
            ("PROMPT.md", dir.join("PROMPT.md")),
        ] {
            let error = rejected(dir, &format!("{VALID}\nreferences.docs = '{path}'"));
            assert!(
                matches!(&error, ConfigError::Reference(name, found) if name == "docs" && found == &expected),
                "{path:?}: {error}"
            );
        }
    }

    #[test]
    fn check_requires_run_manifest() {
        let run = run_dir();
        let dir = run.path();
        fs::write(dir.join("job.toml"), VALID).unwrap();
        assert!(matches!(
            check(dir),
            Err(ConfigError::Read { path, source })
                if path == dir.join("run.toml") && source.kind() == io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn check_output_inside_workspace() {
        let run = run_dir();
        let error = rejected(run.path(), &VALID.replace("project", "."));
        assert!(matches!(error, ConfigError::Output));
    }

    #[test]
    fn check_output_is_symlink() {
        let run = run_dir();
        symlink("project", run.path().join("out")).unwrap();
        assert!(matches!(rejected(run.path(), VALID), ConfigError::Output));
    }

    #[test]
    fn check_output_is_file() {
        let run = run_dir();
        fs::write(run.path().join("out"), "").unwrap();
        assert!(matches!(rejected(run.path(), VALID), ConfigError::Output));
    }

    #[test]
    fn check_reference_inside_output() {
        let run = run_dir();
        fs::create_dir_all(run.path().join("out/docs")).unwrap();
        let error = rejected(
            run.path(),
            &format!("{VALID}\nreferences.docs = 'out/docs'"),
        );
        assert!(matches!(error, ConfigError::Output));
    }

    #[test]
    fn check_prompt_symlink_into_output() {
        let run = run_dir();
        let prompt = run.path().join("PROMPT.md");
        fs::create_dir(run.path().join("out")).unwrap();
        fs::rename(&prompt, run.path().join("out/task.md")).unwrap();
        symlink("out/task.md", prompt).unwrap();
        assert!(matches!(rejected(run.path(), VALID), ConfigError::Output));
    }

    #[test]
    fn resolve_tilde_prefixed_directory_name() {
        let dir = Path::new("/run");
        assert_eq!(
            resolve(dir, Path::new("~cache/project")).unwrap(),
            dir.join("~cache/project")
        );
    }
}
