//! Build the guest entry point and its environment from a host launch plan.

use crate::vm::{Logout, Request};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Guest-side command for all launch modes.
pub const SETUP: &str = "__guest-setup";
/// Provider logout inside the isolated subscription home.
pub const LOGOUT: &str = "__guest-logout";

/// Writable task output.
pub const OUT: &str = "/data/out";
/// Read-only reference shares.
pub const REFS: &str = "/data/refs";
/// Copy-mode seed.
pub const SOURCE: &str = "/data/source";
/// Host-mode checkout.
pub const PROJECT: &str = "/data/project";
/// Stable background workspace.
pub const WORKSPACE: &str = "/workspace";
/// Read-only share for the guest entry point and supervisor prompt.
pub const CONTROL: &str = "/data/control";
/// Supervisor prompt on the control share.
pub const PROMPT: &str = "PROMPT.md";
/// Persistent subscription home shared by login and background work.
pub const HOME: &str = "/var/lib/agentbox/auth";
/// The SDK default omits /usr/local, where image tools often live.
pub const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Guest result, separate from the host's response observations.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LogoutOutcome {
    /// There is no credential file for this provider.
    Absent,
    /// The provider command completed.
    Exit(u8),
    /// The credential path could not be checked safely.
    InvalidStore,
    /// The provider could not be launched.
    Unavailable,
    /// The guest did not finish in time.
    Timeout,
    /// The helper did not return a valid result.
    Failed,
}

/// Only requested bind mounts carry host paths across the VM boundary.
#[derive(Deserialize, Serialize)]
#[serde(
    tag = "mode",
    content = "options",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Setup {
    /// Isolated provider sign-in.
    Login,
    /// Operator command or background supervisor.
    Task {
        /// Where the project lives.
        workspace: Workspace,
        /// Create the stable supervisor paths and subscription home.
        background: bool,
        /// Read-only references also mounted at their original paths.
        binds: Vec<(String, PathBuf)>,
    },
}

/// Guest workspace selection, independent of the host source path.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Workspace {
    /// Read-write checkout.
    Host,
    /// Seed once on the retained disk.
    Persistent,
    /// Seed under /tmp.
    Temporary,
}

/// Private inputs for the SDK. These never enter the saved launch plan.
#[derive(Serialize)]
pub struct Launch {
    sdk: PathBuf,
    mounts: Vec<Mount>,
    stop_marker: Option<PathBuf>,
    terminal: bool,
    logout: Option<Logout>,
    command: Vec<String>,
    env: BTreeMap<String, String>,
    sandbox: Sandbox,
    #[serde(skip_serializing_if = "Option::is_none")]
    rootfs: Option<RootFs>,
}

#[derive(Serialize)]
struct Mount {
    path: String,
    source: PathBuf,
    kind: MountKind,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum MountKind {
    Writable,
    ReadOnly,
    Checkout,
}

/// Gondolin takes a size string and grows smaller images on first boot.
#[derive(Serialize)]
struct RootFs {
    size: String,
}

/// Omit unspecified SDK options so that Gondolin supplies the defaults.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Sandbox {
    vmm: &'static str,
    accel: &'static str,
    image_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    append: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpus: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    root_disk_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    root_disk_format: Option<&'static str>,
}

impl Launch {
    /// Encode the setup argument separately from the target's literal argv.
    /// Reports bind paths that cannot be encoded as JSON.
    pub fn new(request: &Request, control: PathBuf) -> Result<Self, serde_json::Error> {
        let (setup, mut env) = if request.login {
            (Setup::Login, BTreeMap::new())
        } else {
            let workspace = if request.checkout.is_some() {
                Workspace::Host
            } else if request.disk.is_some() {
                Workspace::Persistent
            } else {
                Workspace::Temporary
            };
            let binds = request
                .references
                .iter()
                .filter(|r| r.host_path)
                .map(|r| (r.name.clone(), r.directory.clone()))
                .collect();
            (
                Setup::Task {
                    workspace,
                    background: request.background.is_some(),
                    binds,
                },
                task_environment(request),
            )
        };
        env.insert("PATH".into(), PATH.into());
        let mut command = vec![
            binary(),
            SETUP.into(),
            serde_json::to_string(&setup)?,
            "--".into(),
        ];
        command.extend_from_slice(&request.command);
        Ok(Self {
            sdk: request.sdk.clone(),
            mounts: mounts(request, control),
            stop_marker: request.background.as_ref().map(|b| b.stop_marker.clone()),
            terminal: request.login && request.logout.is_none(),
            logout: request.logout.clone(),
            command,
            env,
            sandbox: Sandbox::new(request),
            rootfs: request.disk_gib.map(|size| RootFs {
                size: format!("{size}G"),
            }),
        })
    }
}

impl Sandbox {
    /// Match the image architecture and hide nested virtualization by default.
    fn new(request: &Request) -> Self {
        let bg = request.background.as_ref();
        let hide_kvm = cfg!(target_arch = "x86_64") && !bg.is_some_and(|b| b.nested_kvm);
        // SDK append replaces the defaults. Preserve its console and initramfs.
        let append = bg.filter(|b| !b.kernel_args.is_empty()).map(|b| {
            let console = if cfg!(target_arch = "aarch64") {
                "ttyAMA0"
            } else {
                "ttyS0"
            };
            format!(
                "console={console} initramfs_async=1 {}",
                b.kernel_args.join(" ")
            )
        });
        Self {
            vmm: "qemu",
            accel: "kvm",
            image_path: request.image.clone(),
            cpu: hide_kvm.then_some("host,vmx=off,svm=off"),
            append,
            memory: request.memory_gib.map(|size| format!("{size}G")),
            cpus: request.cpus,
            root_disk_path: request.disk.clone(),
            root_disk_format: request.disk.as_ref().map(|_| "raw"),
        }
    }
}

/// Executable on the read-only control share.
pub fn binary() -> String {
    format!("{CONTROL}/agentbox")
}

/// Gondolin prefixes each mount with /data.
fn mounts(request: &Request, control: PathBuf) -> Vec<Mount> {
    use MountKind::{Checkout, ReadOnly, Writable};
    let mut mounts = Vec::new();
    let mut add = |path: &str, source, kind| {
        mounts.push(Mount {
            path: path
                .strip_prefix("/data")
                .expect("guest shares start with /data")
                .into(),
            source,
            kind,
        });
    };
    if let Some(output) = &request.output {
        add(OUT, output.clone(), Writable);
    }
    for reference in &request.references {
        add(
            &format!("{REFS}/{}", reference.name),
            reference.directory.clone(),
            ReadOnly,
        );
    }
    if let Some(source) = &request.source {
        add(SOURCE, source.clone(), ReadOnly);
    }
    add(CONTROL, control, ReadOnly);
    if let Some(checkout) = &request.checkout {
        add(PROJECT, checkout.clone(), Checkout);
    }
    mounts
}

/// Trust the mounted checkout without host Git configuration, hooks or keys.
fn task_environment(request: &Request) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = [
        ("AGENTBOX_OUT", OUT),
        ("IS_SANDBOX", "1"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_AUTHOR_NAME", "Agentbox"),
        ("GIT_AUTHOR_EMAIL", "agentbox@localhost"),
        ("GIT_COMMITTER_NAME", "Agentbox"),
        ("GIT_COMMITTER_EMAIL", "agentbox@localhost"),
        ("GIT_CONFIG_COUNT", "3"),
        ("GIT_CONFIG_KEY_0", "safe.directory"),
        ("GIT_CONFIG_VALUE_0", PROJECT),
        ("GIT_CONFIG_KEY_1", "core.hooksPath"),
        ("GIT_CONFIG_VALUE_1", "/dev/null"),
        ("GIT_CONFIG_KEY_2", "commit.gpgSign"),
        ("GIT_CONFIG_VALUE_2", "false"),
    ]
    .map(|(k, v)| (k.into(), v.into()))
    .into();
    if let Some(bg) = &request.background {
        env.insert("AGENTBOX_OUT".into(), format!("{WORKSPACE}/out"));
        if let Some(model) = &bg.model {
            env.insert("AGENTBOX_MODEL".into(), model.clone());
        }
        if let Some(effort) = &bg.effort {
            env.insert("AGENTBOX_EFFORT".into(), effort.clone());
        }
    }
    env
}
