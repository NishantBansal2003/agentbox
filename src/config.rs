//! Validate a run without starting an agent or modifying its workspace.

use crate::agent::Agent;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};

/// Guest directories that a reference shown at its host path must not cover.
const GUEST_SYSTEM_PATHS: [&str; 15] = [
    "/bin",
    "/boot",
    "/data",
    "/dev",
    "/etc",
    "/lib",
    "/lib32",
    "/lib64",
    "/proc",
    "/run",
    "/sbin",
    "/sys",
    "/usr",
    "/var",
    "/workspace",
];

/// Task settings shared by validation and VM launch commands.
pub struct Config {
    /// Canonical host directory containing run.toml and the task's state.
    task_dir: PathBuf,
    /// Agent CLI selected for this run.
    pub agent: Agent,
    /// Optional model name passed to the selected provider CLI.
    pub model: Option<String>,
    /// Optional reasoning effort passed to the selected provider CLI.
    pub effort: Option<String>,
    /// The project directory, storage mode and read-only references.
    pub workspace: Workspace,
    /// Task instructions in the task directory.
    pub prompt: PathBuf,
    /// Host output directory for the run.
    pub output_dir: PathBuf,
    /// Turn limits and session reuse settings for the supervisor.
    pub recovery: Recovery,
    /// Resource limits for the sandbox.
    pub limits: Limits,
    /// Optional guest capabilities that depend on the host.
    pub devices: Devices,
    /// Local Gondolin SDK and guest assets for this task, when selected.
    pub gondolin: Option<Gondolin>,
}

/// Operator-selected Gondolin runtime assets.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gondolin {
    /// Path to the SDK JavaScript module.
    pub sdk: PathBuf,
    /// Path to the local guest asset directory.
    pub image: PathBuf,
    /// Additional arguments for the guest's Linux kernel.
    #[serde(default)]
    pub kernel_args: Vec<String>,
}

/// Values from run.toml before paths and provider settings are validated.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    /// Agent name as written, kept as text so an unknown name can be
    /// reported.
    agent: String,
    /// Model override as written by the user.
    model: Option<String>,
    /// Reasoning effort override as written by the user.
    effort: Option<String>,
    /// Project and reference paths before expansion.
    #[serde(default)]
    workspace: WorkspaceManifest,
    /// Turn budget and session reuse settings.
    #[serde(default)]
    recovery: Recovery,
    /// Resource requests checked against the selected command.
    #[serde(default)]
    limits: Limits,
    /// Requested guest capabilities.
    #[serde(default)]
    devices: Devices,
    /// SDK and image paths before expansion.
    gondolin: Option<Gondolin>,
}

/// Workspace paths as written in the manifest, with the project optional.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceManifest {
    /// Project path as written in the manifest. Optional in copy mode.
    path: Option<PathBuf>,
    /// Whether edits go to the private guest workspace or the host checkout.
    #[serde(default)]
    mode: WorkspaceMode,
    /// Mount names mapped to host paths before expansion.
    #[serde(default)]
    references: BTreeMap<String, ReferenceManifest>,
}

/// A reference as written in the manifest: a path, or a path with options.
#[derive(Deserialize)]
#[serde(untagged, expecting = "a path or a table with path and host_path")]
enum ReferenceManifest {
    /// Directory shown only under `/refs`.
    Path(PathBuf),
    /// Directory with explicit mount options.
    Options(ReferenceOptions),
}

/// Reference options as written in the manifest.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceOptions {
    /// Host directory before expansion.
    path: PathBuf,
    /// Also show the directory at its host path in the guest.
    #[serde(default)]
    host_path: bool,
}

/// Validated project paths and workspace mode.
pub struct Workspace {
    /// Resolved project directory. An empty copy workspace uses `None`.
    pub directory: Option<PathBuf>,
    /// Where the agent saves project edits.
    pub mode: WorkspaceMode,
    /// Named directories in mount name order.
    pub references: Vec<Reference>,
}

/// Where an agent's project changes are saved.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceMode {
    /// Edit a copy in the run's private disk.
    #[default]
    Copy,
    /// Edit the explicitly selected host checkout.
    Host,
}

/// A named read-only directory resolved from the run manifest.
pub struct Reference {
    /// Mount name under `/refs`.
    pub name: String,
    /// Host directory to mount.
    pub directory: PathBuf,
    /// Also show the directory at its host path in the guest.
    pub host_path: bool,
}

/// Per-start retry budget and provider session policy. Omitted keys take
/// their values from `Recovery::default()`.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Recovery {
    /// Turn budget per start or manual resume. Quota retries keep their turn.
    pub attempts: NonZeroU16,
    /// Wall-clock budget for each individual invocation.
    pub timeout_seconds: NonZeroU32,
    /// Reuse the saved provider session across turns and manual resumes.
    pub resume_session: bool,
}

/// Optional task resource limits for a run.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Guest RAM in GiB.
    pub memory_gib: Option<NonZeroU16>,
    /// Minimum guest root disk size in GiB. Gondolin grows smaller disks.
    pub disk_gib: Option<NonZeroU16>,
    /// Requested swap space in GiB. Gondolin rejects nonzero values.
    pub swap_gib: Option<u16>,
    /// Number of virtual CPUs assigned to the guest.
    pub cpus: Option<NonZeroU16>,
    /// Requested process and thread limit. Gondolin rejects this setting.
    pub pids: Option<NonZeroU32>,
}

/// Guest capabilities that depend on the host VM backend.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Devices {
    /// Allow nested virtualization in a background guest where supported.
    #[serde(default)]
    pub kvm: bool,
}

/// Settings or paths that prevent a task from being started safely.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The manifest could not be read or a task path could not be resolved.
    #[error("cannot read {path}: {source}")]
    Read {
        /// Host path that could not be accessed.
        path: PathBuf,
        /// Underlying filesystem error.
        source: io::Error,
    },
    /// The manifest TOML did not match the task schema.
    #[error("invalid {path}: {source}")]
    Parse {
        /// Path to the manifest that was read.
        path: PathBuf,
        /// TOML syntax or deserialization error.
        source: toml::de::Error,
    },
    /// Unrecognized provider name from run.toml.
    #[error("expected agent to be {choices}, got {0:?}", choices = Agent::choices())]
    Agent(String),
    /// Model override is unsuitable as a provider CLI argument.
    #[error("model must be a nonempty model name without whitespace or a leading dash")]
    Model,
    /// Reasoning effort is empty or contains characters outside ASCII a–z.
    #[error("effort must be a nonempty lowercase level, such as 'high'")]
    Effort,
    /// Reference name cannot be used as a single mount path component.
    #[error("invalid reference name {0:?}, use letters, digits, hyphens or underscores")]
    Name(String),
    /// Reference name and path for a directory the task cannot share.
    #[error("reference {0:?} is not an accessible directory: {1}")]
    Reference(String, PathBuf),
    /// Reference name and canonical path of a `host_path` reference that
    /// would cover a guest system directory or an Agentbox mount.
    #[error("reference {0:?} at {path} would hide a guest system directory", path = .1.display())]
    GuestPath(String, PathBuf),
    /// The manifest sets swap without defining the guest memory size.
    #[error("limits.swap_gib requires limits.memory_gib")]
    SwapWithoutMemory,
    /// Host workspace mode needs an explicit checkout path.
    #[error("workspace.mode = 'host' requires workspace.path")]
    MissingHostPath,
    /// An explicit empty project path was supplied.
    #[error("workspace.path must not be empty")]
    EmptyPath,
    /// A path starts with a tilde but the process has no home directory.
    #[error("cannot expand '~' without a home directory")]
    NoHome,
    /// The resolved project path is unavailable as a directory.
    #[error("workspace is not an accessible directory: {0}")]
    Workspace(PathBuf),
    /// Git metadata cannot be mounted as a standalone host checkout.
    #[error(
        "workspace.mode = 'host' requires a standalone Git checkout with .git/config and .git/hooks: {0}"
    )]
    HostCheckout(PathBuf),
    /// A writable checkout and read-only reference share a path.
    #[error("reference {0:?} overlaps the writable host checkout")]
    HostReference(String),
    /// The expected PROMPT.md is unavailable as a file.
    #[error("prompt is not an accessible file: {0}")]
    Prompt(PathBuf),
    /// The output path has an unsafe type or overlaps task inputs.
    #[error("out must be a separate directory outside the project and references")]
    Output,
}

impl Config {
    /// Validate settings and mount paths without creating the output directory.
    ///
    /// # Errors
    ///
    /// Rejects unreadable manifests, invalid settings and invalid mount paths.
    pub fn load(task_dir: &Path) -> Result<Self, ConfigError> {
        let manifest = task_dir.join("run.toml");
        let text = fs::read_to_string(&manifest).map_err(|source| ConfigError::Read {
            path: manifest.clone(),
            source,
        })?;
        let config: Manifest = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: manifest,
            source,
        })?;
        let agent = Agent::parse(&config.agent).ok_or(ConfigError::Agent(config.agent))?;

        if config.limits.swap_gib.is_some() && config.limits.memory_gib.is_none() {
            return Err(ConfigError::SwapWithoutMemory);
        }

        if config.model.as_deref().is_some_and(|model| {
            model.is_empty()
                || model.starts_with('-')
                || model.contains(char::is_whitespace)
                || model.contains(char::is_control)
        }) {
            return Err(ConfigError::Model);
        }
        if config.effort.as_deref().is_some_and(|effort| {
            effort.is_empty() || !effort.bytes().all(|byte| byte.is_ascii_lowercase())
        }) {
            return Err(ConfigError::Effort);
        }

        let workspace = config.workspace.resolve_workspace(task_dir)?;
        let gondolin = config
            .gondolin
            .map(|assets| {
                Ok::<_, ConfigError>(Gondolin {
                    sdk: resolve_manifest_path(task_dir, &assets.sdk)?,
                    image: resolve_manifest_path(task_dir, &assets.image)?,
                    kernel_args: assets.kernel_args,
                })
            })
            .transpose()?;

        let prompt = task_dir.join("PROMPT.md");
        if !prompt.is_file() {
            return Err(ConfigError::Prompt(prompt));
        }
        let resolved_task_dir = canonical_path(task_dir)?;
        let output_dir = workspace.output_directory(&resolved_task_dir, &prompt)?;
        if matches!(workspace.mode, WorkspaceMode::Host) {
            workspace.validate_host_checkout()?;
        }
        Ok(Self {
            task_dir: resolved_task_dir,
            output_dir,
            agent,
            model: config.model,
            effort: config.effort,
            workspace,
            prompt,
            recovery: config.recovery,
            limits: config.limits,
            devices: config.devices,
            gondolin,
        })
    }

    /// Canonical directory containing the task's settings and output.
    pub fn canonical_task_dir(&self) -> &Path {
        &self.task_dir
    }
}

impl WorkspaceManifest {
    /// Resolve the optional project and reference paths relative to the task.
    ///
    /// # Errors
    ///
    /// Returns an error if a path or reference name is invalid.
    fn resolve_workspace(self, task_dir: &Path) -> Result<Workspace, ConfigError> {
        let references = resolve_references(task_dir, self.references)?;
        let directory = self
            .path
            .map(|path| {
                if path.as_os_str().is_empty() {
                    return Err(ConfigError::EmptyPath);
                }
                let directory = resolve_manifest_path(task_dir, &path)?;
                if !directory.is_dir() {
                    return Err(ConfigError::Workspace(directory));
                }
                Ok(directory)
            })
            .transpose()?;
        Ok(Workspace {
            directory,
            mode: self.mode,
            references,
        })
    }
}

impl Workspace {
    /// Resolve the output path and keep its mount separate from inputs.
    ///
    /// # Errors
    ///
    /// Returns an error if paths cannot be resolved or the output is unsafe.
    fn output_directory(&self, task_dir: &Path, prompt: &Path) -> Result<PathBuf, ConfigError> {
        // The canonical parent lets us compare out before it exists.
        let output_dir = task_dir.join("out");
        if output_dir.is_symlink() || (output_dir.exists() && !output_dir.is_dir()) {
            return Err(ConfigError::Output);
        }
        for path in self.directory.as_deref().into_iter().chain([prompt]).chain(
            self.references
                .iter()
                .map(|reference| reference.directory.as_path()),
        ) {
            let input = canonical_path(path)?;
            // A nested path would share files between the input and output
            // mounts.
            if output_dir.starts_with(&input) || input.starts_with(&output_dir) {
                return Err(ConfigError::Output);
            }
        }
        Ok(output_dir)
    }

    /// Require standalone Git metadata and keep references outside the writable
    /// checkout.
    ///
    /// # Errors
    ///
    /// Returns an error for a linked or incomplete checkout, unresolved paths
    /// or overlapping references.
    fn validate_host_checkout(&self) -> Result<(), ConfigError> {
        let directory = self
            .directory
            .as_ref()
            .ok_or(ConfigError::MissingHostPath)?;
        let git = directory.join(".git");
        // Check the entries themselves so Git metadata cannot redirect these
        // mounts outside the checkout.
        if !fs::symlink_metadata(&git).is_ok_and(|meta| meta.is_dir())
            || !fs::symlink_metadata(git.join("config")).is_ok_and(|meta| meta.is_file())
            || !fs::symlink_metadata(git.join("hooks")).is_ok_and(|meta| meta.is_dir())
        {
            return Err(ConfigError::HostCheckout(directory.clone()));
        }
        let workspace_dir = canonical_path(directory)?;
        for reference in &self.references {
            let reference_dir = canonical_path(&reference.directory)?;
            if reference_dir.starts_with(&workspace_dir)
                || workspace_dir.starts_with(&reference_dir)
            {
                return Err(ConfigError::HostReference(reference.name.clone()));
            }
        }
        Ok(())
    }
}

impl Default for Recovery {
    /// Enable session reuse and set the budget for omitted recovery keys.
    fn default() -> Self {
        // Const evaluation enforces positive built-in limits.
        const ATTEMPTS: NonZeroU16 = NonZeroU16::new(8).expect("nonzero attempt budget");
        const TIMEOUT: NonZeroU32 = NonZeroU32::new(3600).expect("nonzero turn timeout");
        Self {
            attempts: ATTEMPTS,
            timeout_seconds: TIMEOUT,
            resume_session: true,
        }
    }
}

/// Resolve reference directories in mount-name order for deterministic checks.
///
/// # Errors
///
/// Returns an error for an invalid mount name, an inaccessible directory, or
/// a host path that would hide a guest system directory.
fn resolve_references(
    task_dir: &Path,
    references: BTreeMap<String, ReferenceManifest>,
) -> Result<Vec<Reference>, ConfigError> {
    let mut resolved = Vec::with_capacity(references.len());
    for (name, reference) in references {
        let (path, host_path) = match reference {
            ReferenceManifest::Path(path) => (path, false),
            ReferenceManifest::Options(options) => (options.path, options.host_path),
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(ConfigError::Name(name));
        }
        if path.as_os_str().is_empty() {
            return Err(ConfigError::Reference(name, path));
        }
        let reference_dir = resolve_manifest_path(task_dir, &path)?;
        if !reference_dir.is_dir() {
            return Err(ConfigError::Reference(name, reference_dir));
        }
        // A reference shown at its host path must not cover the guest's own
        // system directories or Agentbox's mounts.
        if host_path {
            let canonical = canonical_path(&reference_dir)?;
            if GUEST_SYSTEM_PATHS
                .iter()
                .any(|system| canonical.starts_with(system))
            {
                return Err(ConfigError::GuestPath(name, canonical));
            }
        }
        resolved.push(Reference {
            name,
            directory: reference_dir,
            host_path,
        });
    }
    Ok(resolved)
}

/// Expand a leading `~` or resolve the path against the task directory.
///
/// # Errors
///
/// Returns an error if the home directory cannot be found for a tilde path.
fn resolve_manifest_path(task_dir: &Path, path: &Path) -> Result<PathBuf, ConfigError> {
    match path.strip_prefix("~") {
        Ok(rest) => Ok(env::home_dir().ok_or(ConfigError::NoHome)?.join(rest)),
        Err(_) => Ok(task_dir.join(path)),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    const VALID: &str = "agent = 'claude'\n[workspace]\npath = 'project'";

    #[test]
    fn check_requires_run_manifest() {
        let task_fixture = create_task_fixture();
        let task_dir = task_fixture.path();
        fs::write(task_dir.join("job.toml"), VALID).unwrap();
        assert!(matches!(
            Config::load(task_dir),
            Err(ConfigError::Read { path, source })
                if path == task_dir.join("run.toml") && source.kind() == io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn check_truncated_manifest() {
        let task_fixture = create_task_fixture();
        assert_parse_error(task_fixture.path(), "agent = ", "expected literal string");
    }

    #[test]
    fn check_missing_manifest_fields() {
        let task_fixture = create_task_fixture();
        assert_parse_error(
            task_fixture.path(),
            "workspace.path = '.'",
            "missing field `agent`",
        );
    }

    #[test]
    fn check_unknown_manifest_fields() {
        let task_fixture = create_task_fixture();
        for manifest in [
            format!("extra = true\n{VALID}"),
            format!("{VALID}\nextra = true"),
            format!("{VALID}\n[limits]\nextra = 1"),
            format!("{VALID}\n[devices]\nextra = true"),
            format!("{VALID}\n[recovery]\nattempts = 1\ntimeout_seconds = 5\nextra = true"),
        ] {
            assert_parse_error(task_fixture.path(), &manifest, "unknown field `extra`");
        }
    }

    #[test]
    fn check_invalid_limits() {
        let task_fixture = create_task_fixture();
        let task_dir = task_fixture.path();
        for limits in [
            "cpus = 0",
            "cpus = 1.5",
            "pids = 0",
            "memory_gib = 0",
            "memory_gib = 1\nswap_gib = -1",
            "disk_gib = 0",
            "disk_gib = 65536",
        ] {
            let error = manifest_error(task_dir, &format!("{VALID}\n[limits]\n{limits}"));
            assert!(
                matches!(error, ConfigError::Parse { .. }),
                "{limits:?}: {error}"
            );
        }
    }

    #[test]
    fn check_invalid_recovery_bounds() {
        let task_fixture = create_task_fixture();
        for (attempts, timeout) in [(0, 5), (1, 0)] {
            let manifest =
                format!("{VALID}\n[recovery]\nattempts = {attempts}\ntimeout_seconds = {timeout}");
            let error = manifest_error(task_fixture.path(), &manifest);
            assert!(
                matches!(error, ConfigError::Parse { .. }),
                "{manifest:?}: {error}"
            );
        }
    }

    #[test]
    fn check_partial_recovery_keeps_defaults() {
        let task_fixture = create_task_fixture();
        let defaults = Recovery::default();
        for (recovery, attempts, timeout, resume_session) in [
            (
                "",
                defaults.attempts.get(),
                defaults.timeout_seconds.get(),
                true,
            ),
            ("attempts = 3", 3, defaults.timeout_seconds.get(), true),
            ("timeout_seconds = 9", defaults.attempts.get(), 9, true),
            ("attempts = 3\ntimeout_seconds = 9", 3, 9, true),
            (
                "resume_session = false",
                defaults.attempts.get(),
                defaults.timeout_seconds.get(),
                false,
            ),
        ] {
            let manifest = format!("{VALID}\n[recovery]\n{recovery}");
            let config = check_manifest(task_fixture.path(), &manifest).unwrap();
            assert_eq!(
                (
                    config.recovery.attempts.get(),
                    config.recovery.timeout_seconds.get(),
                    config.recovery.resume_session
                ),
                (attempts, timeout, resume_session),
                "{recovery:?}"
            );
        }
    }

    #[test]
    fn check_unknown_agent() {
        let task_fixture = create_task_fixture();
        let error = manifest_error(task_fixture.path(), "agent = 'other'\nworkspace.path = '.'");
        assert_eq!(
            error.to_string(),
            "expected agent to be 'claude' or 'codex', got \"other\""
        );
    }

    #[test]
    fn check_swap_without_memory() {
        let task_fixture = create_task_fixture();
        let error = manifest_error(
            task_fixture.path(),
            &format!("{VALID}\n[limits]\nswap_gib = 0"),
        );
        assert!(matches!(error, ConfigError::SwapWithoutMemory));
    }

    #[test]
    fn check_invalid_model_names() {
        let task_fixture = create_task_fixture();
        for model in ["", "--help", "a b", r"a\u007f"] {
            let error = manifest_error(
                task_fixture.path(),
                &format!("model = \"{model}\"\n{VALID}"),
            );
            assert!(matches!(error, ConfigError::Model), "{model:?}: {error}");
        }
    }

    #[test]
    fn check_invalid_effort_names() {
        let task_fixture = create_task_fixture();
        for effort in ["", "High", "a b", "--help"] {
            let error = manifest_error(
                task_fixture.path(),
                &format!("effort = '{effort}'\n{VALID}"),
            );
            assert!(matches!(error, ConfigError::Effort), "{effort:?}: {error}");
        }
    }

    #[test]
    fn check_invalid_reference_names() {
        let task_fixture = create_task_fixture();
        for name in ["", "../project", "a,b", "docs/x"] {
            let error = manifest_error(
                task_fixture.path(),
                &format!("{VALID}\nreferences.'{name}' = '.'"),
            );
            assert!(
                matches!(&error, ConfigError::Name(found) if found == name),
                "{name:?}: {error}"
            );
        }
    }

    #[test]
    fn check_invalid_reference_paths() {
        let task_fixture = create_task_fixture();
        let task_dir = task_fixture.path();
        for (path, expected) in [
            ("", PathBuf::new()),
            ("missing", task_dir.join("missing")),
            ("PROMPT.md", task_dir.join("PROMPT.md")),
        ] {
            let error = manifest_error(task_dir, &format!("{VALID}\nreferences.docs = '{path}'"));
            assert!(
                matches!(&error, ConfigError::Reference(name, found) if name == "docs" && found == &expected),
                "{path:?}: {error}"
            );
        }
    }

    #[test]
    fn check_reference_on_guest_system_path() {
        let task_fixture = create_task_fixture();
        for path in ["/etc", "/usr/share", "/var/tmp"] {
            let error = manifest_error(
                task_fixture.path(),
                &format!("{VALID}\nreferences.tools = {{ path = '{path}', host_path = true }}"),
            );
            assert_eq!(
                error.to_string(),
                format!("reference \"tools\" at {path} would hide a guest system directory"),
                "{path}"
            );
        }
    }

    #[test]
    fn check_malformed_reference() {
        let task_fixture = create_task_fixture();
        for reference in [
            "{ path = 'project', hostpath = true }",
            "{ host_path = true }",
            "{ path = 'project', host_path = 'yes' }",
            "1",
        ] {
            assert_parse_error(
                task_fixture.path(),
                &format!("agent = 'claude'\nworkspace.references.docs = {reference}"),
                "a path or a table with path and host_path",
            );
        }
    }

    #[test]
    fn check_reference_host_path_option() {
        let task_fixture = create_task_fixture();
        for (reference, host_path) in [
            ("'/etc'", false),
            ("{ path = '/etc' }", false),
            ("{ path = 'project', host_path = false }", false),
            ("{ path = 'project', host_path = true }", true),
        ] {
            let manifest = format!("agent = 'claude'\nworkspace.references.docs = {reference}");
            let config = check_manifest(task_fixture.path(), &manifest).unwrap();
            assert_eq!(
                config.workspace.references[0].host_path, host_path,
                "{reference}"
            );
        }
    }

    #[test]
    fn check_relative_workspace_path() {
        let task_fixture = create_task_fixture();
        let task_dir = task_fixture.path();
        assert_eq!(
            check_manifest(task_dir, VALID)
                .unwrap()
                .workspace
                .directory
                .unwrap(),
            task_dir.join("project")
        );
    }

    #[test]
    fn check_absolute_workspace_path() {
        let task_fixture = create_task_fixture();
        let project = task_fixture.path().join("project");
        let absolute = format!("agent = 'claude'\nworkspace.path = '{}'", project.display());
        assert_eq!(
            check_manifest(task_fixture.path(), &absolute)
                .unwrap()
                .workspace
                .directory
                .unwrap(),
            project
        );
    }

    #[test]
    fn check_empty_workspace_path() {
        let task_fixture = create_task_fixture();
        let error = manifest_error(task_fixture.path(), "agent = 'codex'\nworkspace.path = ''");
        assert!(matches!(error, ConfigError::EmptyPath));
    }

    #[test]
    fn check_workspace_is_not_a_directory() {
        let task_fixture = create_task_fixture();
        let task_dir = task_fixture.path();
        for path in ["absent", "PROMPT.md"] {
            let error = manifest_error(task_dir, &VALID.replace("project", path));
            assert!(
                matches!(&error, ConfigError::Workspace(found) if found == &task_dir.join(path)),
                "{path:?}: {error}"
            );
        }
    }

    #[test]
    fn check_missing_prompt() {
        let task_fixture = create_task_fixture();
        let prompt = task_fixture.path().join("PROMPT.md");
        fs::remove_file(&prompt).unwrap();
        assert!(
            matches!(manifest_error(task_fixture.path(), VALID), ConfigError::Prompt(found) if found == prompt)
        );
    }

    #[test]
    fn check_prompt_is_a_directory() {
        let task_fixture = create_task_fixture();
        let prompt = task_fixture.path().join("PROMPT.md");
        fs::remove_file(&prompt).unwrap();
        fs::create_dir(&prompt).unwrap();
        assert!(
            matches!(manifest_error(task_fixture.path(), VALID), ConfigError::Prompt(found) if found == prompt)
        );
    }

    #[test]
    fn check_output_inside_workspace() {
        let task_fixture = create_task_fixture();
        let error = manifest_error(task_fixture.path(), &VALID.replace("project", "."));
        assert!(matches!(error, ConfigError::Output));
    }

    #[test]
    fn check_output_is_symlink() {
        let task_fixture = create_task_fixture();
        symlink("project", task_fixture.path().join("out")).unwrap();
        assert!(matches!(
            manifest_error(task_fixture.path(), VALID),
            ConfigError::Output
        ));
    }

    #[test]
    fn check_output_is_file() {
        let task_fixture = create_task_fixture();
        fs::write(task_fixture.path().join("out"), "").unwrap();
        assert!(matches!(
            manifest_error(task_fixture.path(), VALID),
            ConfigError::Output
        ));
    }

    #[test]
    fn check_reference_inside_output() {
        let task_fixture = create_task_fixture();
        fs::create_dir_all(task_fixture.path().join("out/docs")).unwrap();
        let error = manifest_error(
            task_fixture.path(),
            &format!("{VALID}\nreferences.docs = 'out/docs'"),
        );
        assert!(matches!(error, ConfigError::Output));
    }

    #[test]
    fn check_prompt_symlink_into_output() {
        let task_fixture = create_task_fixture();
        let prompt = task_fixture.path().join("PROMPT.md");
        fs::create_dir(task_fixture.path().join("out")).unwrap();
        fs::rename(&prompt, task_fixture.path().join("out/task.md")).unwrap();
        symlink("out/task.md", prompt).unwrap();
        assert!(matches!(
            manifest_error(task_fixture.path(), VALID),
            ConfigError::Output
        ));
    }

    #[test]
    fn resolve_manifest_path_handles_tilde_prefixed_directory_name() {
        let task_dir = Path::new("/run");
        assert_eq!(
            resolve_manifest_path(task_dir, Path::new("~cache/project")).unwrap(),
            task_dir.join("~cache/project")
        );
    }

    fn assert_parse_error(task_dir: &Path, manifest: &str, reason: &str) {
        let error = manifest_error(task_dir, manifest);
        assert!(
            matches!(&error, ConfigError::Parse { path, .. } if path == &task_dir.join("run.toml")),
            "{manifest:?}: {error}"
        );
        assert!(error.to_string().contains(reason), "{manifest:?}: {error}");
    }

    fn manifest_error(task_dir: &Path, manifest: &str) -> ConfigError {
        check_manifest(task_dir, manifest)
            .err()
            .expect("the test manifest must be rejected")
    }

    fn check_manifest(task_dir: &Path, manifest: &str) -> Result<Config, ConfigError> {
        fs::write(task_dir.join("run.toml"), manifest).unwrap();
        Config::load(task_dir)
    }

    fn create_task_fixture() -> TempDir {
        let task_dir = tempfile::tempdir().unwrap();
        fs::create_dir(task_dir.path().join("project")).unwrap();
        fs::write(task_dir.path().join("PROMPT.md"), "Run the tests.").unwrap();
        task_dir
    }
}
