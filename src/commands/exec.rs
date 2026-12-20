//! Run an operator-supplied command in a Gondolin VM.

use super::CommandError;
use crate::config::{Config, Gondolin, WorkspaceMode};
use crate::sandbox::{SUBSCRIPTION_ENV, check_tree};
use clap::Args;
use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;

mod lifecycle;
pub use lifecycle::VmWorkerArgs;
pub use lifecycle::{health, logs, open_log, registered_tasks, resume, start, stop};

const BRIDGE: &str = include_str!("../../scripts/gondolin-exec.mjs");

/// Arguments for `agentbox exec`.
#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Path to the pinned Gondolin SDK's dist/src/index.js.
    #[arg(long)]
    sdk: PathBuf,
    /// Directory containing already downloaded Gondolin guest assets.
    #[arg(long)]
    image: PathBuf,
    /// Keep this task's private guest disk between invocations.
    #[arg(long)]
    persist: bool,
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
    /// Guest command and its arguments.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

/// Failures at the host side of the Gondolin bridge.
#[derive(Debug, thiserror::Error)]
pub enum GondolinError {
    /// Canonicalizing a host path failed.
    #[error("cannot resolve Gondolin {kind} at {path}: {source}")]
    Path {
        /// What the path is for, such as the SDK, image, or a guest share.
        kind: &'static str,
        /// Host path supplied by the caller.
        path: PathBuf,
        /// Filesystem error from path resolution.
        source: io::Error,
    },
    /// A resolved host path has the wrong filesystem type.
    #[error("Gondolin {kind} has the wrong file type: {path}")]
    FileType {
        /// What the path is expected to contain.
        kind: &'static str,
        /// Canonical path whose type failed validation.
        path: PathBuf,
    },
    /// The selected command cannot apply one of the requested VM settings.
    #[error("Gondolin exec cannot apply configured swap, process limits or nested KVM")]
    UnsupportedSettings,
    /// A filesystem operation on the private state or its artifacts failed.
    #[error("cannot create private Gondolin state: {0}")]
    State(#[source] io::Error),
    /// The private state path overlaps a runtime asset or guest share.
    #[error("Gondolin state directory overlaps a guest mount: {0}")]
    StateOverlap(PathBuf),
    /// The state path failed its directory, owner, or permissions check.
    #[error("Gondolin state must be a private directory owned by the current user: {0}")]
    StatePermissions(PathBuf),
    /// The lock at this path is held by another invocation.
    #[error("another command is using this task's Gondolin disk: {0}")]
    StateBusy(PathBuf),
    /// Creating the host directory for guest results failed.
    #[error("cannot create task output directory {path}: {source}")]
    Output {
        /// Destination for guest results.
        path: PathBuf,
        /// Filesystem error from directory creation.
        source: io::Error,
    },
    /// Encoding or decoding JSON for a run failed.
    #[error("cannot encode the Gondolin execution request: {0}")]
    Request(#[source] serde_json::Error),
    /// Starting or waiting for a host process failed.
    #[error("cannot run the Gondolin SDK through Node.js: {0}")]
    Launch(#[source] io::Error),
    /// The bridge returned a nonzero status during subscription sign-in.
    #[error("Gondolin subscription login exited with status {0}")]
    LoginExit(u8),
    /// A run's state prevents the requested operation.
    #[error("cannot manage Gondolin run: {0}")]
    Lifecycle(String),
}

/// JSON sent to `scripts/gondolin-exec.mjs` as a Node argument.
/// Background tasks save this same request in `launch.json` for resume.
#[derive(Deserialize, Serialize)]
struct Request {
    /// Host path to the SDK module imported by the bridge.
    sdk: PathBuf,
    /// Host directory containing the guest kernel, initramfs, and base disk.
    image: PathBuf,
    /// Guest executable followed by its argument strings.
    command: Vec<String>,
    /// Host results directory mounted writable at /data/out. Absent at login.
    output: Option<PathBuf>,
    /// Read-only host seed at /data/source. Copy mode can also start empty.
    source: Option<PathBuf>,
    /// Host-mode checkout mounted writable at /data/project.
    checkout: Option<PathBuf>,
    /// Host path to the retained root disk. The bridge seeds it from the image
    /// on first use. An absent path leaves Gondolin in charge of the root disk.
    disk: Option<PathBuf>,
    /// Mount names and host paths for read-only shares under /data/refs.
    references: Vec<(String, PathBuf)>,
    /// Reference names the guest also shows at their host paths.
    host_path_references: Vec<String>,
    /// Guest RAM in GiB, or Gondolin's default when absent.
    memory_gib: Option<u16>,
    /// Minimum root disk size in GiB, or the image's size when absent.
    disk_gib: Option<u16>,
    /// Number of guest virtual CPUs, or Gondolin's default when absent.
    cpus: Option<u16>,
    /// Shell prelude for subscription login. Its presence selects the login
    /// workspace and allows terminal attachment when stdin and stdout are TTYs.
    login_environment: Option<String>,
    /// Settings sent only for start and resume through the detached worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    background: Option<Background>,
}

/// Extra settings for running the Agentbox supervisor inside the guest.
#[derive(Deserialize, Serialize)]
struct Background {
    /// Private host run directory where the bridge checks for the stop marker.
    state: PathBuf,
    /// Host directory with the supervisor binary and prompt, mounted read-only.
    control: PathBuf,
    /// Provider model override forwarded through `AGENTBOX_MODEL`.
    model: Option<String>,
    /// Provider reasoning effort forwarded through `AGENTBOX_EFFORT`.
    effort: Option<String>,
    /// Keep hardware virtualization available to the guest where supported.
    nested_kvm: bool,
    /// Extra arguments appended to the guest Linux kernel command line.
    kernel_args: Vec<String>,
}

impl Request {
    /// Resolve the workspace and references shared by foreground and background
    /// task commands.
    ///
    /// # Errors
    ///
    /// Reports inaccessible assets or directories that cannot be shared.
    fn task(
        config: &Config,
        sdk: &Path,
        image: &Path,
        command: Vec<String>,
    ) -> Result<Self, CommandError> {
        let (sdk, image) = resolve_assets(sdk, image)?;
        let project = config
            .workspace
            .directory
            .as_deref()
            .map(|path| mount_path(path, "workspace"))
            .transpose()?;
        let references = config
            .workspace
            .references
            .iter()
            .map(|reference| {
                Ok((
                    reference.name.clone(),
                    mount_path(&reference.directory, "reference")?,
                ))
            })
            .collect::<Result<_, CommandError>>()?;
        let host_path_references = config
            .workspace
            .references
            .iter()
            .filter(|reference| reference.host_path)
            .map(|reference| reference.name.clone())
            .collect();
        let (source, checkout) = match config.workspace.mode {
            WorkspaceMode::Copy => (project, None),
            WorkspaceMode::Host => (None, project),
        };
        Ok(Self {
            sdk,
            image,
            command,
            output: Some(config.output_dir.clone()),
            source,
            checkout,
            disk: None,
            references,
            host_path_references,
            memory_gib: config.limits.memory_gib.map(std::num::NonZeroU16::get),
            disk_gib: config.limits.disk_gib.map(std::num::NonZeroU16::get),
            cpus: config.limits.cpus.map(std::num::NonZeroU16::get),
            login_environment: None,
            background: None,
        })
    }

    fn project(&self) -> Option<&Path> {
        self.source.as_deref().or(self.checkout.as_deref())
    }
}

impl ExecArgs {
    /// Validate the task and run its command in a fresh VM.
    ///
    /// # Errors
    ///
    /// Reports invalid task settings, inaccessible assets and launch errors.
    pub fn execute(&self) -> Result<u8, CommandError> {
        let config = Config::load(&self.task_dir)?;
        check_resource_limits(&config)?;
        if config.devices.kvm {
            return Err(GondolinError::UnsupportedSettings.into());
        }
        let mut request = Request::task(&config, &self.sdk, &self.image, self.command.clone())?;
        let project = request.project();
        let state = checked_state_path(&config, &request.image, project, &request.references)?;
        let storage = self
            .persist
            .then(|| persistent_disk(&state, &config, &request.image, project, None))
            .transpose()?;
        fs::create_dir_all(&config.output_dir).map_err(|source| GondolinError::Output {
            path: config.output_dir.clone(),
            source,
        })?;
        check_tree(&config.output_dir)?;

        request.disk = storage.as_ref().map(|(disk, _lock)| disk.clone());
        Ok(run(&request)?)
    }
}

/// Return the task's configured Gondolin SDK and image.
///
/// # Errors
///
/// Reports a missing Gondolin section.
pub fn task_assets(config: &Config) -> Result<&Gondolin, GondolinError> {
    config
        .gondolin
        .as_ref()
        .ok_or_else(|| GondolinError::Lifecycle("set [gondolin] sdk and image in run.toml".into()))
}

/// Check the operator's SDK entry point and local VM assets.
///
/// # Errors
/// Reports missing or incorrectly typed runtime paths or a missing section.
pub fn validate_assets(config: &Config) -> Result<(), GondolinError> {
    let assets = task_assets(config)?;
    resolve_assets(&assets.sdk, &assets.image)?;
    Ok(())
}

/// Open a provider's subscription login in a VM with a private credential disk.
///
/// # Errors
///
/// Reports incompatible settings, unsafe state or a failed login process.
pub fn login(config: &Config, sdk: &Path, image: &Path) -> Result<(), CommandError> {
    check_resource_limits(config)?;
    let (sdk, image) = resolve_assets(sdk, image)?;
    let project = config
        .workspace
        .directory
        .as_deref()
        .map(|path| resolve(path, "workspace", true))
        .transpose()?;
    let project = project.as_deref();
    let state = checked_state_path(config, &image, project, &[])?;
    let (disk, _lock) =
        persistent_disk(&state, config, &image, project, Some(config.agent.name()))?;
    let command = std::iter::once(config.agent.name())
        .chain(config.agent.login_args().iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let request = Request {
        sdk,
        image,
        command,
        output: None,
        source: None,
        checkout: None,
        disk: Some(disk),
        references: Vec::new(),
        host_path_references: Vec::new(),
        memory_gib: config.limits.memory_gib.map(std::num::NonZeroU16::get),
        disk_gib: config.limits.disk_gib.map(std::num::NonZeroU16::get),
        cpus: config.limits.cpus.map(std::num::NonZeroU16::get),
        login_environment: Some(SUBSCRIPTION_ENV.to_owned()),
        background: None,
    };
    let status = run(&request)?;
    if status != 0 {
        return Err(GondolinError::LoginExit(status).into());
    }
    Ok(())
}

/// Reject resource settings the Gondolin backend cannot apply.
///
/// # Errors
///
/// Reports a nonzero swap limit or a configured process limit.
fn check_resource_limits(config: &Config) -> Result<(), GondolinError> {
    if config.limits.swap_gib.is_some_and(|swap| swap != 0) || config.limits.pids.is_some() {
        return Err(GondolinError::UnsupportedSettings);
    }
    Ok(())
}

/// Select and lock a private disk using the task, image and workspace identity.
///
/// # Errors
///
/// Reports unsafe directory metadata and competing runs.
fn persistent_disk(
    state: &Path,
    config: &Config,
    image: &Path,
    project: Option<&Path>,
    login_provider: Option<&str>,
) -> Result<(PathBuf, rustix::fd::OwnedFd), GondolinError> {
    ensure_private_directory(state)?;
    let mut hash = Sha256::new();
    if let Some(provider) = login_provider {
        hash.update(b"login\0");
        hash.update(provider.as_bytes());
        hash.update([0]);
    }
    hash.update([u8::from(matches!(
        config.workspace.mode,
        WorkspaceMode::Host
    ))]);
    for path in [image].into_iter().chain(project) {
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
    }
    let key = format!("{:x}", hash.finalize());
    let disk = state.join(format!("{key}.ext4"));
    let lock = lock_path(&disk.with_extension("lock"))?;
    Ok((disk, lock))
}

/// Create owner-only runtime storage or validate an existing directory.
///
/// # Errors
///
/// Rejects symlinks and directories with unexpected ownership or permissions.
fn ensure_private_directory(state: &Path) -> Result<(), GondolinError> {
    match fs::DirBuilder::new().mode(0o700).create(state) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(GondolinError::State(error)),
    }
    let metadata = fs::symlink_metadata(state).map_err(GondolinError::State)?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(GondolinError::StatePermissions(state.to_owned()));
    }
    Ok(())
}

fn lock_path(path: &Path) -> Result<rustix::fd::OwnedFd, GondolinError> {
    let lock = open(
        path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|error| GondolinError::State(error.into()))?;
    match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(lock),
        Err(rustix::io::Errno::WOULDBLOCK) => Err(GondolinError::StateBusy(path.to_owned())),
        Err(error) => Err(GondolinError::State(error.into())),
    }
}

/// Keep the task's private state outside every guest share.
///
/// # Errors
///
/// Returns an error for an overlapping host path.
fn checked_state_path(
    config: &Config,
    image: &Path,
    project: Option<&Path>,
    references: &[(String, PathBuf)],
) -> Result<PathBuf, GondolinError> {
    let state = config.canonical_task_dir().join(".agentbox-gondolin");
    let mut mounts = project
        .into_iter()
        .chain([image, config.output_dir.as_path()])
        .chain(references.iter().map(|(_, path)| path.as_path()));
    if mounts.any(|path| state.starts_with(path) || path.starts_with(&state)) {
        return Err(GondolinError::StateOverlap(state));
    }
    Ok(state)
}

/// Prepare an absolute directory that can be shared with the guest.
///
/// # Errors
///
/// Reports missing directories, invalid file types and special files.
fn mount_path(path: &Path, kind: &'static str) -> Result<PathBuf, CommandError> {
    let path = resolve(path, kind, true)?;
    check_tree(&path)?;
    Ok(path)
}

/// Resolve the SDK file and guest image directory.
///
/// # Errors
///
/// Reports missing paths and mismatched file types.
fn resolve_assets(sdk: &Path, image: &Path) -> Result<(PathBuf, PathBuf), GondolinError> {
    Ok((resolve(sdk, "SDK", false)?, resolve(image, "image", true)?))
}

/// Resolve an operator-supplied SDK or image and confirm its type.
///
/// # Errors
///
/// Reports missing paths and mismatched file types.
fn resolve(path: &Path, kind: &'static str, directory: bool) -> Result<PathBuf, GondolinError> {
    let resolved = path.canonicalize().map_err(|source| GondolinError::Path {
        kind,
        path: path.to_owned(),
        source,
    })?;
    let valid = if directory {
        resolved.is_dir()
    } else {
        resolved.is_file()
    };
    if !valid {
        return Err(GondolinError::FileType {
            kind,
            path: resolved,
        });
    }
    Ok(resolved)
}

/// Send the request to the Node bridge and return its process exit status.
/// Node inherits stdout and stderr, which the worker redirects for saved runs.
///
/// # Errors
///
/// Reports state directory, JSON serialization or child process failures.
fn run(request: &Request) -> Result<u8, GondolinError> {
    let state = tempfile::tempdir().map_err(GondolinError::State)?;
    let request = serde_json::to_string(request).map_err(GondolinError::Request)?;
    let mut node = Command::new("node");
    node.env_clear()
        .env("HOME", state.path())
        .env("XDG_CACHE_HOME", state.path().join("cache"))
        .env("XDG_CONFIG_HOME", state.path().join("config"))
        .env("XDG_STATE_HOME", state.path().join("state"))
        .env("TMPDIR", state.path())
        .current_dir(state.path());
    if let Some(path) = env::var_os("PATH") {
        node.env("PATH", path);
    }
    let status = node
        .args(["--input-type=module", "--eval", BRIDGE, "--", &request])
        .status()
        .map_err(GondolinError::Launch)?;
    Ok(u8::try_from(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
    )
    .unwrap_or(1))
}
