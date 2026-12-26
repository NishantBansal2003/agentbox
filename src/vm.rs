//! Launch Gondolin VMs through the Node bridge and keep their host state safe.

use crate::config::{Config, Gondolin, Limits, WorkspaceMode};
use crate::guest::{self, Launch, LogoutOutcome};
use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
use rustix::process::{Pid, Signal, kill_process};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io::{self, Read, Seek};
use std::num::NonZeroU16;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

/// Node script that drives the Gondolin SDK, embedded in the binary.
const BRIDGE: &str = include_str!("../scripts/gondolin-exec.mjs");

/// Directory in each task that holds Agentbox's private host state.
pub const STATE_DIR: &str = ".agentbox-gondolin";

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
    /// Encoding JSON for a run or its status failed.
    #[error("cannot encode the Gondolin execution request: {0}")]
    Request(#[source] serde_json::Error),
    /// The saved launch plan could not be decoded.
    #[error(
        "cannot read the saved launch plan; start a new task if another Agentbox version \
         started this run: {0}"
    )]
    LaunchPlan(#[source] serde_json::Error),
    /// A record in the run registry could not be decoded.
    #[error("cannot read the Agentbox run registry: {0}")]
    Registry(#[source] serde_json::Error),
    /// Starting or waiting for a host process failed.
    #[error("cannot run the Gondolin SDK through Node.js: {0}")]
    Launch(#[source] io::Error),
    /// The bridge returned a nonzero status during subscription sign-in.
    #[error("Gondolin subscription login exited with status {0}")]
    LoginExit(u8),
    /// A run's state prevents the requested operation.
    #[error("cannot manage Gondolin run: {0}")]
    Lifecycle(String),
    /// A directory selected for sharing could not be opened for inspection.
    #[error("cannot resolve {path}: {source}")]
    ShareOpen {
        /// Directory the walk was trying to open.
        path: PathBuf,
        /// Error returned when opening the directory.
        source: io::Error,
    },
    /// Reading a directory entry or its type failed during the walk.
    #[error("cannot inspect sandbox input: {0}")]
    ShareInspect(#[source] io::Error),
    /// Path to an unsupported entry, such as a socket, FIFO, or device.
    #[error("sandbox input contains a special file: {0}")]
    SpecialFile(PathBuf),
}

/// JSON sent to `scripts/gondolin-exec.mjs` as a Node argument.
/// Background tasks save this same request in `launch.json` for resume.
#[derive(Deserialize, Serialize)]
pub struct Request {
    /// Host path to the SDK module imported by the bridge.
    pub sdk: PathBuf,
    /// Host directory containing the guest kernel, initramfs, and base disk.
    pub image: PathBuf,
    /// Guest executable followed by its argument strings.
    pub command: Vec<String>,
    /// Host results directory mounted writable at /data/out. Absent at login.
    pub output: Option<PathBuf>,
    /// Read-only host seed at /data/source. Copy mode can also start empty.
    pub source: Option<PathBuf>,
    /// Host-mode checkout mounted writable at /data/project.
    pub checkout: Option<PathBuf>,
    /// Host path to the retained root disk. The bridge seeds it from the image
    /// on first use. An absent path leaves Gondolin in charge of the root disk.
    pub disk: Option<PathBuf>,
    /// Mount names and host paths for read-only shares under /data/refs.
    pub references: Vec<(String, PathBuf)>,
    /// Reference names the guest also shows at their host paths.
    pub host_path_references: Vec<String>,
    /// Guest RAM in GiB, or Gondolin's default when absent.
    pub memory_gib: Option<u16>,
    /// Minimum root disk size in GiB, or the image's size when absent.
    pub disk_gib: Option<u16>,
    /// Number of guest virtual CPUs, or Gondolin's default when absent.
    pub cpus: Option<u16>,
    /// Select isolated subscription setup for login or logout.
    pub login: bool,
    /// Transient cleanup inputs never accepted from a saved plan.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    logout: Option<Logout>,
    /// Settings sent only for start and resume through the detached worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<Background>,
}

/// A retained disk used only as the backing file of a disposable overlay.
#[derive(Serialize)]
struct Logout {
    disk: PathBuf,
    targets: [Target; 2],
}

/// The only requests whose responses count toward confirmation.
#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct Target {
    provider: String,
    method: String,
    host: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    provider: String,
    outcome: LogoutOutcome,
    observations: Vec<Observation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    target: Target,
    status: u16,
}

/// Extra settings for running the Agentbox supervisor inside the guest.
#[derive(Deserialize, Serialize)]
pub struct Background {
    /// Host file whose creation asks the bridge to stop the VM.
    pub stop_marker: PathBuf,
    /// Host directory with the supervisor binary and prompt, mounted read-only.
    pub control: PathBuf,
    /// Provider model override forwarded through `AGENTBOX_MODEL`.
    pub model: Option<String>,
    /// Provider reasoning effort forwarded through `AGENTBOX_EFFORT`.
    pub effort: Option<String>,
    /// Keep hardware virtualization available to the guest where supported.
    pub nested_kvm: bool,
    /// Extra arguments appended to the guest Linux kernel command line.
    pub kernel_args: Vec<String>,
}

impl Request {
    /// Build a request with the task's VM limits and no shares.
    ///
    /// # Errors
    ///
    /// Reports a missing or mistyped SDK or image.
    pub fn new(
        config: &Config,
        sdk: &Path,
        image: &Path,
        command: Vec<String>,
    ) -> Result<Self, GondolinError> {
        let mut request = Self::isolated(sdk, image, command)?;
        request.apply_limits(&config.limits);
        Ok(request)
    }

    /// Resolve runtime assets without inspecting or sharing a workspace.
    fn isolated(sdk: &Path, image: &Path, command: Vec<String>) -> Result<Self, GondolinError> {
        Ok(Self {
            sdk: resolve(sdk, "SDK", false)?,
            image: resolve(image, "image", true)?,
            command,
            output: None,
            source: None,
            checkout: None,
            disk: None,
            references: Vec::new(),
            host_path_references: Vec::new(),
            memory_gib: None,
            disk_gib: None,
            cpus: None,
            login: false,
            background: None,
            logout: None,
        })
    }

    /// Use the task's memory, CPU and disk limits. Gondolin never shrinks a
    /// disk, so a smaller disk limit keeps the current size.
    pub fn apply_limits(&mut self, limits: &Limits) {
        self.memory_gib = limits.memory_gib.map(NonZeroU16::get);
        self.cpus = limits.cpus.map(NonZeroU16::get);
        self.disk_gib = self.disk_gib.max(limits.disk_gib.map(NonZeroU16::get));
    }

    /// Build a request that shares the task's workspace, references and
    /// output, as foreground and background task commands do.
    ///
    /// # Errors
    ///
    /// Reports inaccessible assets or directories that cannot be shared.
    pub fn task(
        config: &Config,
        sdk: &Path,
        image: &Path,
        command: Vec<String>,
    ) -> Result<Self, GondolinError> {
        let mut request = Self::new(config, sdk, image, command)?;
        let workspace = &config.workspace;
        let project = workspace
            .directory
            .as_deref()
            .map(|path| mount_path(path, "workspace"))
            .transpose()?;
        match workspace.mode {
            WorkspaceMode::Copy => request.source = project,
            WorkspaceMode::Host => request.checkout = project,
        }
        for reference in &workspace.references {
            let directory = mount_path(&reference.directory, "reference")?;
            request.references.push((reference.name.clone(), directory));
            if reference.host_path {
                request.host_path_references.push(reference.name.clone());
            }
        }
        request.output = Some(config.output_dir.clone());
        Ok(request)
    }

    /// Return the shared project directory in either workspace mode.
    pub fn project(&self) -> Option<&Path> {
        self.source.as_deref().or(self.checkout.as_deref())
    }
}

impl Target {
    fn new(provider: &str, host: &str, path: &str) -> Self {
        Self {
            provider: provider.into(),
            method: "POST".into(),
            host: host.into(),
            path: path.into(),
        }
    }

    /// Require a matching host response during this provider's invocation.
    fn confirmed(&self, report: Report) -> Result<bool, GondolinError> {
        let fail = |reason: &str| lifecycle_error(format!("{}: {reason}", self.provider));
        if report.provider != self.provider {
            return Err(fail("unexpected logout report"));
        }
        match report.outcome {
            LogoutOutcome::Absent if report.observations.is_empty() => Ok(false),
            LogoutOutcome::Exit(0) => {
                let mut last = None;
                for observation in report.observations {
                    if observation.target == *self {
                        if (200..300).contains(&observation.status) {
                            return Ok(true);
                        }
                        last = Some(observation.status);
                    }
                }
                Err(fail(&last.map_or_else(
                    || "no matching revocation response".into(),
                    |status| format!("revocation returned HTTP {status}"),
                )))
            }
            LogoutOutcome::Exit(code) => Err(fail(&format!("logout exited {code}"))),
            LogoutOutcome::InvalidStore => Err(fail("cannot check credential store")),
            LogoutOutcome::Unavailable => Err(fail("cannot run provider CLI")),
            LogoutOutcome::Timeout => Err(fail("logout timed out")),
            LogoutOutcome::Absent | LogoutOutcome::Failed => {
                Err(fail("invalid guest logout result"))
            }
        }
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
        .ok_or_else(|| lifecycle_error("set [gondolin] sdk and image in run.toml"))
}

/// Check the operator's SDK entry point and local VM assets.
///
/// # Errors
///
/// Reports missing or incorrectly typed runtime paths or a missing section.
pub fn validate_assets(config: &Config) -> Result<(), GondolinError> {
    let assets = task_assets(config)?;
    resolve(&assets.sdk, "SDK", false)?;
    resolve(&assets.image, "image", true)?;
    Ok(())
}

/// Reject resource settings the Gondolin backend cannot apply.
///
/// # Errors
///
/// Reports a nonzero swap limit or a configured process limit.
pub fn check_resource_limits(config: &Config) -> Result<(), GondolinError> {
    if config.limits.swap_gib.is_some_and(|swap| swap != 0) || config.limits.pids.is_some() {
        return Err(GondolinError::UnsupportedSettings);
    }
    Ok(())
}

/// Select and lock a private disk using the task, image and workspace identity.
/// Login and background tasks pass their provider so they share credentials.
///
/// # Errors
///
/// Reports unsafe directory metadata and competing runs.
pub fn persistent_disk(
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
    let disk = state.join(format!("{:x}.ext4", hash.finalize()));
    let lock = lock_path(&disk.with_extension("lock"))?;
    Ok((disk, lock))
}

/// Create owner-only runtime storage or validate an existing directory.
///
/// # Errors
///
/// Rejects symlinks and directories with unexpected ownership or permissions.
pub fn ensure_private_directory(state: &Path) -> Result<(), GondolinError> {
    match fs::DirBuilder::new().mode(0o700).create(state) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(GondolinError::State(error)),
    }
    validate_private_directory(state)
}

/// Reject linked, foreign or non-private state without creating it.
///
/// # Errors
///
/// Reports inaccessible or unsafe state directories.
pub fn validate_private_directory(state: &Path) -> Result<(), GondolinError> {
    let metadata = fs::symlink_metadata(state).map_err(GondolinError::State)?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(GondolinError::StatePermissions(state.to_owned()));
    }
    Ok(())
}

/// Publish the current executable atomically in a private control share.
///
/// # Errors
///
/// Reports insecure directories and failures to copy or replace the binary.
pub fn install_binary(control: &Path) -> Result<(), GondolinError> {
    ensure_private_directory(control)?;
    let binary = env::current_exe().map_err(GondolinError::State)?;
    let staged = tempfile::NamedTempFile::new_in(control).map_err(GondolinError::State)?;
    fs::copy(binary, staged.path()).map_err(GondolinError::State)?;
    staged
        .persist(control.join("agentbox"))
        .map_err(|e| GondolinError::State(e.error))?;
    Ok(())
}

/// Take an exclusive, non-blocking lock on a file, creating it if needed.
///
/// # Errors
///
/// Reports a lock held by another process or a file that cannot be opened.
pub fn lock_path(path: &Path) -> Result<rustix::fd::OwnedFd, GondolinError> {
    open_lock(path, OFlags::CREATE)
}

/// Lock an existing path without changing state during the preview.
///
/// # Errors
///
/// Reports missing, inaccessible or busy locks.
pub fn lock_existing(path: &Path) -> Result<rustix::fd::OwnedFd, GondolinError> {
    open_lock(path, OFlags::empty())
}

/// Reject competing holders and symlinks.
fn open_lock(path: &Path, flags: OFlags) -> Result<rustix::fd::OwnedFd, GondolinError> {
    let lock = open(
        path,
        OFlags::WRONLY | flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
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
pub fn checked_state_path(
    config: &Config,
    image: &Path,
    project: Option<&Path>,
    references: &[(String, PathBuf)],
) -> Result<PathBuf, GondolinError> {
    let state = config.canonical_task_dir().join(STATE_DIR);
    let mut mounts = project
        .into_iter()
        .chain([image, config.output_dir.as_path()])
        .chain(references.iter().map(|(_, path)| path.as_path()));
    if mounts.any(|path| state.starts_with(path) || path.starts_with(&state)) {
        return Err(GondolinError::StateOverlap(state));
    }
    Ok(state)
}

/// Resolve an absolute directory and check that it can be shared.
///
/// # Errors
///
/// Reports missing directories, invalid file types and special files.
pub fn mount_path(path: &Path, kind: &'static str) -> Result<PathBuf, GondolinError> {
    let path = resolve(path, kind, true)?;
    check_tree(&path)?;
    Ok(path)
}

/// Resolve an operator-supplied path and confirm its type.
///
/// # Errors
///
/// Reports missing paths and mismatched file types.
pub fn resolve(path: &Path, kind: &'static str, directory: bool) -> Result<PathBuf, GondolinError> {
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

/// Reject special files such as host sockets before sharing a directory.
/// Walk directories without following symlinks.
///
/// # Errors
///
/// Returns an error if an entry cannot be read or is a special file.
pub fn check_tree(directory: &Path) -> Result<(), GondolinError> {
    let entries = fs::read_dir(directory).map_err(|source| GondolinError::ShareOpen {
        path: directory.into(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(GondolinError::ShareInspect)?;
        let kind = entry.file_type().map_err(GondolinError::ShareInspect)?;
        if kind.is_dir() {
            check_tree(&entry.path())?;
        } else if !kind.is_file() && !kind.is_symlink() {
            return Err(GondolinError::SpecialFile(entry.path()));
        }
    }
    Ok(())
}

/// Send the request to the Node bridge and return its process exit status.
/// Node inherits stdout and stderr, which the worker redirects for saved runs.
///
/// # Errors
///
/// Reports state directory, JSON serialization or child process failures.
pub fn run(request: &Request) -> Result<u8, GondolinError> {
    run_bridge(request, None)
}

/// Wait for Node to close the VM before propagating signals or errors.
fn run_bridge(request: &Request, report: Option<fs::File>) -> Result<u8, GondolinError> {
    // Bound the delay between a signal to the parent and Node's shutdown.
    const SIGNAL_POLL: Duration = Duration::from_millis(20);
    // Keep the first signal even if both arrive
    // before the next poll, and let Node finish closing QEMU under lock.
    static FIRST_SIGNAL: AtomicI32 = AtomicI32::new(0);
    static HANDLERS: std::sync::OnceLock<Result<(), io::Error>> = std::sync::OnceLock::new();
    if let Err(error) = HANDLERS.get_or_init(|| {
        for signal in [Signal::INT, Signal::TERM] {
            let number = signal.as_raw();
            // SAFETY: The handler performs only a lock-free atomic operation.
            unsafe {
                signal_hook::low_level::register(number, move || {
                    let _ = FIRST_SIGNAL.compare_exchange(
                        0,
                        number,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                })
            }?;
        }
        Ok(())
    }) {
        return Err(GondolinError::Launch(io::Error::other(error.to_string())));
    }
    let state = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(GondolinError::State)?;
    let control = if let Some(background) = &request.background {
        background.control.clone()
    } else {
        let control = state.path().join("control");
        install_binary(&control)?;
        control
    };
    let launch = Launch::new(request, control).map_err(GondolinError::Request)?;
    fs::write(
        state.path().join("bridge.json"),
        serde_json::to_vec(&launch).map_err(GondolinError::Request)?,
    )
    .map_err(GondolinError::State)?;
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
    if let Some(file) = report {
        node.stdin(Stdio::null()).stdout(file).stderr(Stdio::null());
    }
    let mut child = node
        .args(["--input-type=module", "--eval", BRIDGE, "--", &request])
        .spawn()
        .map_err(GondolinError::Launch)?;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(GondolinError::Launch)? {
            break status;
        }
        if let Some(signal) = Signal::from_named_raw(FIRST_SIGNAL.load(Ordering::Relaxed)) {
            let _ = kill_process(Pid::from_child(&child), signal);
            break child.wait().map_err(GondolinError::Launch)?;
        }
        std::thread::sleep(SIGNAL_POLL);
    };
    drop(state);
    let signal = FIRST_SIGNAL.load(Ordering::Relaxed);
    if signal != 0 {
        signal_hook::low_level::emulate_default_handler(signal).map_err(GondolinError::Launch)?;
    }
    Ok(exit_code(status))
}

/// Use the shell convention for a signalled VM bridge or guest utility.
pub fn exit_code(status: std::process::ExitStatus) -> u8 {
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    u8::try_from(code).unwrap_or(1)
}

/// Report a run state that prevents the requested operation.
pub fn lifecycle_error(message: impl Into<String>) -> GondolinError {
    GondolinError::Lifecycle(message.into())
}

/// Boot one disk read-only and collect providers with confirmed sign-outs.
///
/// # Errors
///
/// Reject missing assets, VM failures and incomplete or unconfirmed reports.
pub fn sign_out(
    assets: &Gondolin,
    limits: &Limits,
    disk: &Path,
) -> Result<Vec<String>, GondolinError> {
    // Two bounded observation lists and the guest outcomes fit in 8 KiB.
    const REPORT_LIMIT: u64 = 8192;
    let mut request = Request::isolated(
        &assets.sdk,
        &assets.image,
        vec![guest::BINARY.into(), guest::LOGOUT.into()],
    )?;
    request.apply_limits(limits);
    request.disk_gib = None;
    request.login = true;
    request.logout = Some(Logout {
        disk: disk.to_owned(),
        targets: [
            Target::new("claude", "platform.claude.com", "/v1/oauth/token/revoke"),
            Target::new("codex", "auth.openai.com", "/oauth/revoke"),
        ],
    });
    let mut file = tempfile::tempfile().map_err(GondolinError::State)?;
    let writer = file.try_clone().map_err(GondolinError::State)?;
    let code = run_bridge(&request, Some(writer))?;
    if code != 0 {
        return Err(lifecycle_error(format!(
            "logout VM did not start (exit {code}). Check KVM, SDK and image. The disk may be damaged"
        )));
    }

    if file.metadata().map_err(GondolinError::State)?.len() > REPORT_LIMIT {
        return Err(lifecycle_error("oversized logout report"));
    }
    file.rewind().map_err(GondolinError::State)?;
    let reports: Vec<Report> = serde_json::from_reader(file.take(REPORT_LIMIT))
        .map_err(|_| lifecycle_error("invalid logout report"))?;
    let mut confirmed = Vec::new();
    let targets = request.logout.expect("logout request").targets;
    let complete = reports.len() == targets.len();
    for (target, report) in targets.into_iter().zip(reports) {
        if target.confirmed(report)? {
            confirmed.push(target.provider);
        }
    }
    if !complete {
        return Err(lifecycle_error("incomplete logout report"));
    }
    Ok(confirmed)
}
