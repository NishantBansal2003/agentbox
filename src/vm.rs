//! Launch Gondolin VMs through the Node bridge and keep their host state safe.

use crate::config::{Config, Gondolin, Limits, WorkspaceMode};
use crate::guest::{self, Launch, LogoutOutcome};
use fs_err as fs;
use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
use rustix::process::{Pid, Signal, kill_process};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{DirBuilder, File, Permissions};
use std::io::{self, Read, Seek};
use std::num::NonZeroU16;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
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
    /// Foreground commands cannot use nested virtualization.
    #[error("Gondolin exec cannot provide nested KVM")]
    NestedKvm,
    /// Filesystem errors already carry their operation and path.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// Report a filesystem operation outside fs-err.
    #[error("cannot {0} {1}: {2}")]
    File(&'static str, PathBuf, #[source] io::Error),
    /// The current binary is needed for the worker and guest.
    #[error("cannot locate the running agentbox binary: {0}")]
    CurrentExe(#[source] io::Error),
    /// Starting or managing the worker failed.
    #[error("cannot run the VM worker: {0}")]
    Worker(#[source] io::Error),
    /// The command could not write its response.
    #[error("cannot write to stdout: {0}")]
    Stdout(#[source] io::Error),
    /// The private state path overlaps a runtime asset or guest share.
    #[error("Gondolin state directory overlaps a guest mount: {0}")]
    StateOverlap(PathBuf),
    /// The state path failed its directory, owner, or permissions check.
    #[error("Gondolin state must be a private directory owned by the current user: {0}")]
    StatePermissions(PathBuf),
    /// The lock at this path is held by another invocation.
    #[error("another command is using this task's Gondolin disk: {0}")]
    StateBusy(PathBuf),
    /// A saved JSON file could not be written.
    #[error("cannot write JSON to {0}: {1}")]
    Save(PathBuf, #[source] serde_json::Error),
    /// The bridge launch settings could not be encoded.
    #[error("cannot encode bridge.json: {0}")]
    Bridge(#[source] serde_json::Error),
    /// The execution request could not be encoded.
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
    #[error("no retained Gondolin run for this task")]
    NoRun,
    #[error("VM worker exited before launch; see agentbox logs")]
    WorkerExited,
    #[error("VM worker did not acknowledge launch")]
    WorkerTimeout,
    #[error("invalid VM exit status")]
    InvalidExit,
    #[error("no host state directory is configured")]
    NoStateDirectory,
    #[error("logout helper requires guest setup")]
    OutsideGuest,
    #[error("unknown logout provider")]
    UnknownProvider,
    #[error("missing retained VM disk")]
    MissingDisk,
    #[error("only an unfinished, stopped VM can be resumed")]
    CannotResume,
    #[error("task already has a running VM")]
    Running,
    #[error("task already has a retained run; use resume")]
    Retained,
    #[error("timed out waiting for the Gondolin VM to stop")]
    StopTimeout,
    #[error("cannot access temporary logout report: {0}")]
    ReportIo(#[source] io::Error),
    #[error("oversized logout report")]
    OversizedReport,
    #[error("invalid logout report")]
    InvalidReport,
    #[error("incomplete logout report")]
    IncompleteReport,
    #[error(
        "logout VM did not start (exit {0}). Check KVM, SDK and image. The disk may be damaged"
    )]
    LogoutStart(u8),
    #[error("{0}: {1}")]
    Logout(String, String),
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
    pub fn new(config: &Config, command: Vec<String>) -> Result<Self, GondolinError> {
        let mut request = Self::isolated(&config.gondolin, command)?;
        request.apply_limits(&config.limits);
        Ok(request)
    }

    /// Resolve runtime assets without inspecting or sharing a workspace.
    fn isolated(assets: &Gondolin, command: Vec<String>) -> Result<Self, GondolinError> {
        Ok(Self {
            sdk: resolve(&assets.sdk, "SDK", false)?,
            image: resolve(&assets.image, "image", true)?,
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
    pub fn task(config: &Config, command: Vec<String>) -> Result<Self, GondolinError> {
        let mut request = Self::new(config, command)?;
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
        let fail = |reason: &str| GondolinError::Logout(self.provider.clone(), reason.into());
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

/// Check the operator's SDK entry point and local VM assets.
///
/// # Errors
///
/// Reports missing or incorrectly typed runtime paths.
pub fn validate_assets(assets: &Gondolin) -> Result<(), GondolinError> {
    resolve(&assets.sdk, "SDK", false)?;
    resolve(&assets.image, "image", true)?;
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
    match DirBuilder::new().mode(0o700).create(state) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(GondolinError::File("create directory", state.into(), error)),
    }
    validate_private_directory(state)
}

/// Reject linked, foreign or non-private state without creating it.
///
/// # Errors
///
/// Reports inaccessible or unsafe state directories.
pub fn validate_private_directory(state: &Path) -> Result<(), GondolinError> {
    let metadata = fs::symlink_metadata(state)?;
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
    let binary = env::current_exe().map_err(GondolinError::CurrentExe)?;
    let staged = tempfile::NamedTempFile::new_in(control)
        .map_err(|e| GondolinError::File("create temporary file in", control.into(), e))?;
    fs::copy(binary, staged.path())?;
    staged
        .persist(control.join("agentbox"))
        .map_err(|e| GondolinError::File("install", control.join("agentbox"), e.error))?;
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
    .map_err(|error| GondolinError::File("open lock", path.into(), error.into()))?;
    match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(lock),
        Err(rustix::io::Errno::WOULDBLOCK) => Err(GondolinError::StateBusy(path.to_owned())),
        Err(error) => Err(GondolinError::File("lock", path.into(), error.into())),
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
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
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
fn run_bridge(request: &Request, report: Option<File>) -> Result<u8, GondolinError> {
    // Bound the delay between a signal to the parent and Node's shutdown.
    const SIGNAL_POLL: Duration = Duration::from_millis(20);
    // Keep interrupts pending between disks during cleanup.
    static SIGNALS: LazyLock<[(Signal, Arc<AtomicBool>); 2]> = LazyLock::new(|| {
        [Signal::INT, Signal::TERM].map(|signal| (signal, Arc::new(AtomicBool::new(false))))
    });
    for (signal, flag) in SIGNALS.iter() {
        signal_hook::flag::register(signal.as_raw(), Arc::clone(flag))
            .map_err(GondolinError::Launch)?;
    }
    let pending = || {
        SIGNALS
            .iter()
            .find_map(|(signal, flag)| flag.load(Ordering::Relaxed).then_some(*signal))
    };
    let state = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| GondolinError::File("create temporary directory in", env::temp_dir(), e))?;
    let control = if let Some(background) = &request.background {
        background.control.clone()
    } else {
        let control = state.path().join("control");
        install_binary(&control)?;
        control
    };
    let launch = Launch::new(request, control).map_err(GondolinError::Bridge)?;
    fs::write(
        state.path().join("bridge.json"),
        serde_json::to_vec(&launch).map_err(GondolinError::Bridge)?,
    )?;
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
    let mut forwarded = None;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(GondolinError::Launch)? {
            break status;
        }
        if let Some(signal) = pending() {
            forwarded = Some(signal);
            let _ = kill_process(Pid::from_child(&child), signal);
            break child.wait().map_err(GondolinError::Launch)?;
        }
        std::thread::sleep(SIGNAL_POLL);
    };
    drop(state);
    if let Some(signal) = forwarded.or_else(pending) {
        signal_hook::low_level::emulate_default_handler(signal.as_raw())
            .map_err(GondolinError::Launch)?;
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
    let mut request = Request::isolated(assets, vec![guest::BINARY.into(), guest::LOGOUT.into()])?;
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
    let mut file = tempfile::tempfile()
        .map_err(|e| GondolinError::File("create logout report in", env::temp_dir(), e))?;
    let writer = file.try_clone().map_err(GondolinError::ReportIo)?;
    let code = run_bridge(&request, Some(writer))?;
    if code != 0 {
        return Err(GondolinError::LogoutStart(code));
    }

    if file.metadata().map_err(GondolinError::ReportIo)?.len() > REPORT_LIMIT {
        return Err(GondolinError::OversizedReport);
    }
    file.rewind().map_err(GondolinError::ReportIo)?;
    let reports: Vec<Report> = serde_json::from_reader(file.take(REPORT_LIMIT))
        .map_err(|_| GondolinError::InvalidReport)?;
    let mut confirmed = Vec::new();
    let targets = request.logout.expect("logout request").targets;
    let complete = reports.len() == targets.len();
    for (target, report) in targets.into_iter().zip(reports) {
        if target.confirmed(report)? {
            confirmed.push(target.provider);
        }
    }
    if !complete {
        return Err(GondolinError::IncompleteReport);
    }
    Ok(confirmed)
}
