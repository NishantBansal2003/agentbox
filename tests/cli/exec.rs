//! Gondolin CLI argument routing and host environment isolation.

use super::{CLAUDE, CODEX};
use crate::common::{Action, Sandbox, Step, assert_command_failure};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

const ARGS: &[&str] = &["exec", "run", "--", "printf", "a b"];

/// VM request fields captured by the fake Node process for exec tests.
#[derive(Deserialize, Serialize)]
struct Request {
    /// Resolved SDK entry point and guest image.
    sdk: PathBuf,
    image: PathBuf,
    /// Guest executable and arguments, before any shell preparation.
    command: Vec<String>,
    /// Host directory exported for results.
    output: Option<PathBuf>,
    /// Read-only seed mount in copy mode.
    source: Option<PathBuf>,
    /// Writable project mount in host mode.
    checkout: Option<PathBuf>,
    /// Host disk path present only when exec is asked to persist.
    disk: Option<PathBuf>,
    /// Expected pairs of guest mount name and host path.
    references: Vec<(String, PathBuf)>,
    /// Reference names the guest also shows at their host paths.
    host_path_references: Vec<String>,
    /// RAM in GiB forwarded from the manifest.
    memory_gib: Option<u16>,
    /// Minimum root disk size in GiB forwarded from the manifest.
    disk_gib: Option<u16>,
    /// Virtual CPU count forwarded from the manifest.
    cpus: Option<u16>,
    /// Login uses a private workspace.
    login: bool,
}

#[test]
fn exec_sends_validated_settings_to_a_clean_node_process() {
    let home = Sandbox::new();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    let project = root.join("run/project");
    fs::create_dir_all(project.join(".git/hooks")).unwrap();
    fs::write(project.join(".git/config"), "").unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    fs::create_dir(root.join("tools")).unwrap();

    for (mode, source, checkout, prefix) in [
        ("copy", Some(&project), None, ".."),
        ("host", None, Some(&project), "~"),
    ] {
        fs::write(
            root.join("run/run.toml"),
            format!(
                "agent = 'codex'\n[gondolin]\nsdk='{prefix}/sdk.mjs'\nimage='{prefix}/image'\n[workspace]\npath = 'project'\nmode = '{mode}'\nreferences.docs = '../docs'\nreferences.tools = {{ path = '../tools', host_path = true }}\n[limits]\nmemory_gib = 3\ndisk_gib = 20\ncpus = 1\n"
            ),
        )
        .unwrap();
        let index = home.expect(&Step::new("node", Action::Request, 23));
        let output = home
            .command(ARGS)
            .env("GH_TOKEN", "synthetic-token")
            .env("SSH_AUTH_SOCK", "synthetic-socket")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(23), "{mode}: {output:?}");
        let request: Request = serde_json::from_slice(&output.stdout).unwrap();
        let call = home.call(index);
        assert_eq!(output.stdout, call.argv[4].as_bytes(), "{mode}");
        assert_eq!(
            serde_json::to_vec(&request).unwrap(),
            output.stdout,
            "{mode}"
        );
        assert_eq!(request.sdk, root.join("sdk.mjs"), "{mode}");
        assert_eq!(request.image, root.join("image"), "{mode}");
        assert!(!request.login, "{mode}");
        assert_eq!(request.command, ["printf", "a b"], "{mode}");
        assert_eq!(request.output, Some(root.join("run/out")), "{mode}");
        assert_eq!(request.source.as_ref(), source, "{mode}");
        assert_eq!(request.checkout.as_ref(), checkout, "{mode}");
        assert_eq!(
            request.references,
            [
                ("docs".into(), root.join("docs")),
                ("tools".into(), root.join("tools"))
            ],
            "{mode}"
        );
        assert_eq!(request.host_path_references, ["tools"], "{mode}");
        assert_eq!(request.memory_gib, Some(3), "{mode}");
        assert_eq!(request.disk_gib, Some(20), "{mode}");
        assert_eq!(request.cpus, Some(1), "{mode}");
        assert_eq!(request.disk, None, "{mode}");
    }
}

#[test]
fn exec_preserves_arguments_and_streams() {
    let home = super::runs::fixture();
    let mut step = Step::new("node", Action::Output, 42);
    step.stdout = b"out\xff".to_vec();
    step.stderr = b"error\n".to_vec();
    let index = home.expect(&step);
    let mut args = ARGS.to_vec();
    args.extend(["--help", "", "-"]);
    let output = home.input(&args, b"input\0");
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(output.stdout, step.stdout);
    assert_eq!(output.stderr, step.stderr);
    let call = home.call(index);
    assert_eq!(call.stdin, b"input\0");
    assert!(!call.cwd.exists());
    let request: Request = serde_json::from_str(&call.argv[4]).unwrap();
    assert_eq!(request.command, ["printf", "a b", "--help", "", "-"]);
}

#[test]
fn exec_reports_missing_assets_or_node() {
    for (path, expected) in [
        ("sdk.mjs", "cannot resolve Gondolin SDK at run/../sdk.mjs: "),
        ("image", "cannot resolve Gondolin image at run/../image: "),
        ("bin/node", "cannot run the Gondolin SDK through Node.js: "),
        ("tmp", "cannot create private Gondolin state: "),
    ] {
        let home = super::runs::fixture();
        fs::rename(home.path().join(path), home.path().join("missing")).unwrap();
        let output = home.run(ARGS);
        let message = assert_command_failure(&output);
        assert!(message.starts_with(expected), "{path}: {message}");
    }
}

#[test]
fn exec_reports_unencodable_request() {
    let home = super::runs::fixture();
    let sdk = std::ffi::OsStr::from_bytes(b"invalid-\xff");
    fs::write(home.path().join(sdk), "").unwrap();
    fs::rename(home.path().join("sdk.mjs"), home.path().join("old")).unwrap();
    symlink(sdk, home.path().join("sdk.mjs")).unwrap();
    let output = home.run(ARGS);
    assert_eq!(
        assert_command_failure(&output),
        "cannot encode the Gondolin execution request: path contains invalid UTF-8 characters\n"
    );
}

#[test]
fn exec_rejects_nested_special_files_but_skips_symlinks() {
    for share in ["project", "out", "docs"] {
        let home = super::runs::fixture();
        let task = home.path().join("run");
        fs::write(
            task.join("run.toml"),
            format!("{CLAUDE}\n[workspace]\npath='project'\nreferences.docs='docs'"),
        )
        .unwrap();
        fs::create_dir(task.join("docs")).unwrap();
        let dir = task.join(share).join("nested");
        fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("input.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let output = home.run(ARGS);
        assert_eq!(
            assert_command_failure(&output),
            format!(
                "sandbox input contains a special file: {}\n",
                socket.display()
            ),
            "{share}"
        );
        fs::rename(&socket, task.join("outside")).unwrap();
        symlink(task.join("outside"), &socket).unwrap();
        let index = home.expect(&Step::new("node", Action::Request, 0));
        let output = home.run(ARGS);
        assert_eq!(output.status.code(), Some(0), "{share}");
        assert_eq!(
            output.stdout,
            home.call(index).argv[4].as_bytes(),
            "{share}"
        );
    }
}

#[test]
fn exec_refuses_image_overlap_in_both_directions() {
    let home = super::runs::fixture();
    let state = home.path().join("run/.agentbox-gondolin");
    fs::create_dir_all(state.join("image")).unwrap();
    for image in ["run", "run/.agentbox-gondolin/image"] {
        fs::write(home.path().join("run/run.toml"),
            format!("agent='codex'\nworkspace.path='project'\n[gondolin]\nsdk='../sdk.mjs'\nimage='../{image}'")).unwrap();
        let output = home.run(ARGS);
        assert_eq!(
            assert_command_failure(&output),
            format!(
                "Gondolin state directory overlaps a guest mount: {}\n",
                state.display()
            ),
            "{image}"
        );
    }
}

#[test]
fn exec_rejects_settings_it_cannot_apply() {
    let home = Sandbox::new();
    for limits in [
        "[limits]\nmemory_gib = 3\nswap_gib = 1\n",
        "[limits]\npids = 16\n",
        "[devices]\nkvm = true\n",
    ] {
        fs::write(
            home.path().join("run/run.toml"),
            format!("{CODEX}\n{limits}"),
        )
        .unwrap();
        let output = home.run(ARGS);
        assert_eq!(
            assert_command_failure(&output).trim_end(),
            "Gondolin exec cannot apply configured swap, process limits or nested KVM",
            "{limits}"
        );
    }
}

#[test]
fn exec_reports_a_signalled_bridge() {
    let home = Sandbox::new();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(root.join("run/run.toml"), CODEX).unwrap();
    home.expect(&Step::new("node", Action::Signal, 0));

    let output = home.run(ARGS);
    assert_eq!(output.status.code(), Some(143), "{output:?}");
}

#[test]
fn exec_keeps_a_stable_disk_and_excludes_concurrent_use() {
    let home = Sandbox::new();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(root.join("run/run.toml"), CODEX).unwrap();
    home.expect(&Step::new("node", Action::Request, 0));
    home.expect(&Step::new("node", Action::Request, 0));
    let mut args = ARGS.to_vec();
    args.insert(1, "--persist");

    let run = || home.run(&args);
    let disk = |output: std::process::Output| {
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Request>(&output.stdout)
            .unwrap()
            .disk
            .unwrap()
    };
    let path = disk(run());
    assert!(path.starts_with(root.join("run/.agentbox-gondolin")));
    let digest = Sha256::digest(format!("\0{}/image\0", root.display()));
    assert_eq!(
        path,
        root.join(format!("run/.agentbox-gondolin/{digest:x}.ext4"))
    );
    assert_eq!(
        path.parent()
            .unwrap()
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(disk(run()), path);
    let lock = fs::File::open(path.with_extension("lock")).unwrap();
    flock(&lock, FlockOperation::LockExclusive).unwrap();
    let output = run();
    assert!(
        assert_command_failure(&output)
            .contains("another command is using this task's Gondolin disk")
    );
    drop(lock);
    fs::rename(path.with_extension("lock"), root.join("other-lock")).unwrap();
    symlink(root.join("other-lock"), path.with_extension("lock")).unwrap();
    assert!(assert_command_failure(&run()).contains("cannot create private Gondolin state"));
}

#[test]
fn exec_refuses_to_persist_inside_a_guest_share() {
    let home = Sandbox::new();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::create_dir_all(root.join("run/.agentbox-gondolin/input")).unwrap();
    fs::write(
        root.join("run/run.toml"),
        format!("{CODEX}\n[workspace.references]\nstate = '.agentbox-gondolin/input'\n"),
    )
    .unwrap();
    let mut args = ARGS.to_vec();
    args.insert(1, "--persist");
    let output = home.run(&args);
    assert!(
        assert_command_failure(&output).contains("Gondolin state directory overlaps a guest mount")
    );
}

#[test]
fn exec_rejects_workspaces_inside_private_state() {
    let home = Sandbox::new();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    let state = root.join("run/.agentbox-gondolin");
    let project = state.join("project");
    fs::create_dir_all(project.join(".git/hooks")).unwrap();
    fs::write(project.join(".git/config"), "").unwrap();
    for mode in ["copy", "host"] {
        fs::write(
            root.join("run/run.toml"),
            format!("{CODEX}\n[workspace]\nmode = '{mode}'\npath = '.agentbox-gondolin/project'\n"),
        )
        .unwrap();
        let output = home.run(ARGS);
        assert_eq!(
            assert_command_failure(&output),
            format!(
                "Gondolin state directory overlaps a guest mount: {}\n",
                state.display()
            ),
            "{mode}"
        );
    }
}

#[test]
fn exec_requires_private_state_directory_metadata() {
    let home = Sandbox::new();
    let root = home.path();
    let state = root.join("run/.agentbox-gondolin");
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(root.join("run/run.toml"), CODEX).unwrap();
    let mut args = ARGS.to_vec();
    args.insert(1, "--persist");
    let run = || home.run(&args);

    fs::write(&state, "").unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(assert_command_failure(&run()).contains("Gondolin state must be a private directory"));

    fs::remove_file(&state).unwrap();
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(assert_command_failure(&run()).contains("Gondolin state must be a private directory"));
}

#[test]
fn login_in_a_vm_uses_subscription_args_without_task_shares() {
    let home = Sandbox::new();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(
        root.join("run/run.toml"),
        format!("{CODEX}\n[workspace]\npath = 'project'\n[limits]\nmemory_gib = 3\nswap_gib = 0\ndisk_gib = 20\n"),
    )
    .unwrap();
    home.expect(&Step::new("node", Action::Request, 0));

    let output = home.run(&["login", "run"]);
    assert!(output.status.success(), "{output:?}");
    let request: Request = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        request.command,
        [
            "codex",
            "login",
            "-c",
            "forced_login_method=chatgpt",
            "-c",
            "cli_auth_credentials_store=file",
            "--device-auth"
        ]
    );
    assert_eq!(request.output, None);
    assert_eq!(request.source, None);
    assert_eq!(request.checkout, None);
    assert_eq!(request.references, [] as [(String, PathBuf); 0]);
    assert!(
        request
            .disk
            .unwrap()
            .starts_with(root.join("run/.agentbox-gondolin"))
    );
    assert_eq!(request.disk_gib, Some(20));
    assert!(request.login);
    assert!(!home.call(0).cwd.exists());
    assert!(!root.join("run/out").exists());
}

#[test]
fn login_shares_the_provider_disk_with_start() {
    let home = super::runs::fixture();
    let root = home.path();
    fs::write(root.join("run/run.toml"),"agent='claude'\nworkspace.path='project'\ndevices.kvm=true\n[gondolin]\nsdk='../sdk.mjs'\nimage='~/image'").unwrap();
    let index = home.expect(&Step::new("node", Action::Output, 0));
    let result = home.run(&["login", "run"]);
    assert_eq!(result.status.code(), Some(0));
    assert_eq!(result.stdout, b"");
    assert_eq!(result.stderr, b"");
    let login = home.call(index);
    let digest = Sha256::digest(format!(
        "login\0claude\0\0{0}/image\0{0}/run/project\0",
        root.display()
    ));
    let disk = root.join(format!("run/.agentbox-gondolin/{digest:x}.ext4"));
    let request: Request = serde_json::from_str(&login.argv[4]).unwrap();
    assert_eq!(request.command, ["claude", "auth", "login", "--claudeai"]);
    assert!(request.login);
    assert_eq!(request.disk, Some(disk.clone()));
    super::runs::assert_success(&home, &["start", "run"]);
    super::runs::assert_success(&home, &["stop", "run"]);
    let saved: Request = serde_json::from_str(&home.launch()).unwrap();
    assert_eq!(saved.disk, Some(disk));
    assert_eq!(saved.sdk, root.join("sdk.mjs"));
    assert_eq!(saved.image, root.join("image"));
    assert_eq!(request.sdk, saved.sdk);
    assert_eq!(request.image, saved.image);
}

#[test]
fn login_reports_bridge_failure() {
    let home = super::runs::fixture();
    fs::write(
        home.path().join("run/run.toml"),
        "agent='codex'\n[gondolin]\nsdk='~/sdk.mjs'\nimage='~/image'",
    )
    .unwrap();
    let index = home.expect(&Step::new("node", Action::Output, 23));
    let output = home.run(&["login", "run"]);
    assert_eq!(
        assert_command_failure(&output),
        "Gondolin subscription login exited with status 23\n"
    );
    assert!(!home.call(index).cwd.exists());
    let assets: Request = serde_json::from_str(&home.call(index).argv[4]).unwrap();
    assert_eq!(assets.sdk, home.path().join("sdk.mjs"));
    assert_eq!(assets.image, home.path().join("image"));
}

#[test]
fn login_cleans_up_on_interrupt() {
    use std::os::unix::process::ExitStatusExt;
    for signal in [2, 15] {
        let home = super::runs::fixture();
        let index = home.expect(&Step::new("node", Action::Interrupt, signal));
        let output = home.run(&["login", "run"]);
        assert_eq!(
            output.status.signal(),
            Some(i32::from(signal)),
            "{output:?}"
        );
        assert_eq!(output.stderr, b"", "{signal}");
        assert!(!home.call(index).cwd.exists(), "{signal}");
    }
}

#[test]
fn login_handles_one_terminal_interrupt_gracefully() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let home = super::runs::fixture();
    let index = home.expect(&Step::new("node", Action::TerminalInterrupt, 2));
    let output = home
        .command(&["login", "run"])
        .process_group(0)
        .output()
        .unwrap();
    assert_eq!(output.status.signal(), Some(2), "{output:?}");
    assert_eq!(output.stdout, b"flushed\n");
    assert_eq!(output.stderr, b"");
    assert!(!home.call(index).cwd.exists());
}

#[test]
fn login_waits_for_graceful_shutdown_after_repeated_signals() {
    use std::os::unix::process::ExitStatusExt;
    for signal in [2, 15] {
        let home = super::runs::fixture();
        let index = home.expect(&Step::new("node", Action::RepeatedInterrupt, signal));
        let output = home.run(&["login", "run"]);
        assert_eq!(
            output.status.signal(),
            Some(i32::from(signal)),
            "{output:?}"
        );
        assert_eq!(output.stdout, b"flushed\n", "{signal}");
        assert_eq!(output.stderr, b"", "{output:?}");
        assert!(!home.call(index).cwd.exists(), "{signal}");
    }
}

#[test]
fn login_cleans_up_when_node_is_missing() {
    let home = super::runs::fixture();
    fs::remove_file(home.path().join("bin/node")).unwrap();
    let output = home.run(&["login", "run"]);
    assert!(
        assert_command_failure(&output).contains("cannot run the Gondolin SDK through Node.js")
    );
    assert_eq!(fs::read_dir(home.path().join("tmp")).unwrap().count(), 0);
}

#[test]
fn login_in_a_vm_rejects_unsupported_limits() {
    let home = Sandbox::new();
    for limits in [
        "[limits]\nmemory_gib = 3\nswap_gib = 1\n",
        "[limits]\npids = 16\n",
    ] {
        fs::write(
            home.path().join("run/run.toml"),
            format!("{CODEX}\n{limits}"),
        )
        .unwrap();
        let output = home.run(&["login", "run"]);
        assert!(
            assert_command_failure(&output)
                .contains("cannot apply configured swap, process limits"),
            "{limits}"
        );
    }
}

#[test]
fn guest_setup_validates_before_side_effects() {
    let home = Sandbox::new();
    let run = |json: &str, target: &str| home.run(&["__guest-setup", json, "--", target]);
    let invalid = "invalid guest setup request\n";
    let task = r#"{"mode":"task","options":{"workspace":"host","background":false,"binds":[]}}"#;
    for input in [
        "{",
        r#"{"task":["host",false,[]]}"#,
        r#"["login",null]"#,
        r#"["task",{"workspace":"host","background":false,"binds":[]}]"#,
        r#"{"mode":"login","remove":[],"set":{}}"#,
        r#"{"mode":"task","options":{"workspace":"host","background":false,"binds":[],"env":{}}}"#,
        r#"{"mode":"task","options":{"workspace":"other","background":false,"binds":[]}}"#,
    ] {
        assert_eq!(
            assert_command_failure(&run(input, "missing")),
            invalid,
            "{input}"
        );
    }
    assert_eq!(assert_command_failure(&run(task, "")), invalid);
    assert_eq!(
        assert_command_failure(&run(task, "missing")),
        "guest setup must run from /data/control/agentbox\n"
    );
    let marker = home.path().join("never created");
    for path in ["relative", "/", "/etc", "/tmp/../bin", "/tmp/./a", "/a\0x"] {
        let binds =
            serde_json::to_string(&[("first", marker.to_str().unwrap()), ("bad", path)]).unwrap();
        let input = task.replace("[]", &binds);
        assert_eq!(
            assert_command_failure(&run(&input, "missing")),
            format!("reference \"bad\" at {path} would hide a guest system directory\n")
        );
        assert!(!marker.exists());
    }
}
