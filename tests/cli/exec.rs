//! Gondolin CLI argument routing and host environment isolation.

use super::{CLAUDE, CODEX};
use crate::common::{Action, Sandbox, Step, assert_command_failure};
use rustix::fs::{FlockOperation, flock};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

const ARGS: &[&str] = &["exec", "run", "--", "printf", "a b"];
const PERSIST: &[&str] = &["exec", "--persist", "run", "--", "printf", "a b"];

pub const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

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

    for (mode, workspace, prefix) in [("copy", "temporary", ".."), ("host", "host", "~")] {
        fs::write(
            root.join("run/run.toml"),
            format!(
                "agent = 'codex'\n[gondolin]\nsdk='{prefix}/sdk.mjs'\nimage='{prefix}/image'\n[workspace]\npath = 'project'\nmode = '{mode}'\nreferences.docs = '../docs'\nreferences.tools = {{ path = '../tools', host_path = true }}\n[limits]\nmemory_gib = 3\ndisk_gib = 20\ncpus = 1\n"
            ),
        )
        .unwrap();
        let index = home.expect(&Step::new("node", Action::Output, 23));
        let output = home
            .command(ARGS)
            .env("GH_TOKEN", "synthetic-token")
            .env("SSH_AUTH_SOCK", "synthetic-socket")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(23), "{mode}: {output:?}");
        assert_eq!(output.stdout, b"", "{mode}");
        let call = home.call(index);
        let mut options = sandbox_options(root);
        options["memory"] = json!("3G");
        options["cpus"] = json!(1);
        let setup = format!(
            r#"{{"mode":"task","options":{{"workspace":"{workspace}","background":false,"binds":[["tools","{}/tools"]]}}}}"#,
            root.display()
        );
        let control =
            json!({"path":"/control","source":call.cwd.join("control"),"kind":"read-only"});
        let (first, second) = if mode == "copy" {
            (
                json!({"path":"/source","source":project,"kind":"read-only"}),
                control,
            )
        } else {
            (
                control,
                json!({"path":"/project","source":project,"kind":"checkout"}),
            )
        };
        assert_eq!(
            call.bridge,
            json!({
                "sdk":root.join("sdk.mjs"), "sandbox":options, "rootfs":{"size":"20G"},
                "terminal":false, "stop_marker":null, "logout":null, "mounts":[
                    {"path":"/out","source":root.join("run/out"),"kind":"writable"},
                    {"path":"/refs/docs","source":root.join("docs"),"kind":"read-only"},
                    {"path":"/refs/tools","source":root.join("tools"),"kind":"read-only"},
                    first,second
                ],
                "command":["/data/control/agentbox","__guest-setup",setup,"--","printf","a b"],
                "env":task_env()
            }),
            "{mode}"
        );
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
    assert_eq!(
        call.bridge["command"].as_array().unwrap()[4..],
        ["printf", "a b", "--help", "", "-"]
    );
}

#[test]
fn exec_reports_missing_assets_or_node() {
    for (path, expected) in [
        ("sdk.mjs", "cannot resolve Gondolin SDK at run/../sdk.mjs: "),
        ("image", "cannot resolve Gondolin image at run/../image: "),
        ("bin/node", "cannot run the Gondolin SDK through Node.js: "),
        ("tmp", "cannot create temporary directory in "),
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
        "cannot encode bridge.json: path contains invalid UTF-8 characters\n"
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
        let index = home.expect(&Step::new("node", Action::Output, 0));
        let output = home.run(ARGS);
        assert_eq!(output.status.code(), Some(0), "{share}");
        assert_eq!(output.stdout, b"", "{share}");
        assert_eq!(home.call(index).bridge["command"][4], "printf", "{share}");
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
fn exec_rejects_nested_kvm() {
    let home = Sandbox::new();
    fs::write(
        home.path().join("run/run.toml"),
        format!("{CODEX}\n[devices]\nkvm = true\n"),
    )
    .unwrap();
    assert_eq!(
        assert_command_failure(&home.run(ARGS)),
        "Gondolin exec cannot provide nested KVM\n"
    );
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
fn exec_keeps_a_stable_private_disk() {
    let home = persistent_task();
    let root = home.path();
    let path = exec_disk(&home);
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
    assert_eq!(exec_disk(&home), path);
}

#[test]
fn exec_refuses_a_busy_disk() {
    let home = persistent_task();
    let path = exec_disk(&home).with_extension("lock");
    let lock = fs::File::open(&path).unwrap();
    flock(&lock, FlockOperation::LockExclusive).unwrap();
    assert_eq!(
        assert_command_failure(&home.run(PERSIST)),
        format!(
            "another command is using this task's Gondolin disk: {}\n",
            path.display()
        )
    );
}

#[test]
fn exec_rejects_a_linked_disk_lock() {
    let home = persistent_task();
    let path = exec_disk(&home).with_extension("lock");
    let target = home.path().join("other-lock");
    fs::rename(&path, &target).unwrap();
    symlink(target, &path).unwrap();
    assert!(
        assert_command_failure(&home.run(PERSIST))
            .starts_with(&format!("cannot open lock {}: ", path.display()))
    );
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
    assert_eq!(
        assert_command_failure(&home.run(PERSIST)),
        format!(
            "Gondolin state directory overlaps a guest mount: {}\n",
            root.join("run/.agentbox-gondolin").display()
        )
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
    let expected = format!(
        "Gondolin state must be a private directory owned by the current user: {}\n",
        state.display()
    );
    fs::write(&state, "").unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(assert_command_failure(&home.run(PERSIST)), expected);

    fs::remove_file(&state).unwrap();
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(assert_command_failure(&home.run(PERSIST)), expected);
}

#[test]
fn login_in_a_vm_uses_subscription_args_without_task_shares() {
    let home = Sandbox::new();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(
        root.join("run/run.toml"),
        format!(
            "{CODEX}\n[workspace]\npath = 'project'\n[limits]\nmemory_gib = 3\ndisk_gib = 20\n"
        ),
    )
    .unwrap();
    home.expect(&Step::new("node", Action::Output, 0));

    let output = home.run(&["login", "run"]);
    assert!(output.status.success(), "{output:?}");
    let call = home.call(0);
    let digest = Sha256::digest(format!(
        "login\0codex\0\0{0}/image\0{0}/run/project\0",
        root.display()
    ));
    let mut options = sandbox_options(root);
    options["memory"] = json!("3G");
    options["rootDiskFormat"] = json!("raw");
    options["rootDiskPath"] = json!(root.join(format!("run/.agentbox-gondolin/{digest:x}.ext4")));
    assert_eq!(
        call.bridge,
        json!({
            "sdk":root.join("sdk.mjs"), "sandbox":options, "rootfs":{"size":"20G"},
            "terminal":true, "stop_marker":null, "logout":null, "env":{"PATH":PATH},
            "mounts":[{"path":"/control","source":call.cwd.join("control"),"kind":"read-only"}],
            "command":["/data/control/agentbox","__guest-setup",r#"{"mode":"login"}"#,"--",
                "codex","login","-c","forced_login_method=chatgpt","-c","cli_auth_credentials_store=file","--device-auth"]
        })
    );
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
    let request = login.bridge;
    assert_eq!(
        request["command"].as_array().unwrap()[4..],
        ["claude", "auth", "login", "--claudeai"]
    );
    assert_eq!(request["terminal"], true);
    assert_eq!(request["sandbox"]["rootDiskPath"], json!(disk));
    super::runs::assert_success(&home, &["start", "run"]);
    super::runs::assert_success(&home, &["stop", "run"]);
    let saved: Value = serde_json::from_str(&home.launch()).unwrap();
    assert_eq!(saved["disk"], json!(disk));
    assert_eq!(saved["sdk"], json!(root.join("sdk.mjs")));
    assert_eq!(saved["image"], json!(root.join("image")));
    assert_eq!(request["sdk"], saved["sdk"]);
    assert_eq!(request["sandbox"]["imagePath"], saved["image"]);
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
    let assets = home.call(index).bridge;
    assert_eq!(assets["sdk"], json!(home.path().join("sdk.mjs")));
    assert_eq!(
        assets["sandbox"]["imagePath"],
        json!(home.path().join("image"))
    );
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
fn guest_setup_validates_before_side_effects() {
    let home = Sandbox::new();
    let run = |json: &str, target: &str| home.run(&["__guest-setup", json, "--", target]);
    let invalid = "invalid guest setup request\n";
    let task = r#"{"mode":"task","options":{"workspace":"host","background":false,"binds":[]}}"#;
    for input in [
        "{",
        r#"{"options":{}}"#,
        r#"{"mode":"login","extra":true}"#,
        r#"{"mode":"task","options":{"workspace":"host","background":false,"binds":[],"env":{}}}"#,
        r#"{"mode":"task","options":{"workspace":"other","background":false,"binds":[]}}"#,
    ] {
        assert_eq!(
            assert_command_failure(&run(input, "missing")),
            invalid,
            "{input}"
        );
    }
    assert_eq!(
        assert_command_failure(&run(task, "missing")),
        "guest setup must run from /data/control/agentbox\n"
    );
}

#[test]
fn guest_setup_requires_a_target() {
    let output = Sandbox::new().run(&["__guest-setup", r#"{"mode":"login"}"#, "--"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"");
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("required arguments were not provided")
    );
}

fn persistent_task() -> Sandbox {
    let home = Sandbox::new();
    fs::write(home.path().join("sdk.mjs"), "").unwrap();
    fs::create_dir(home.path().join("image")).unwrap();
    fs::write(home.path().join("run/run.toml"), CODEX).unwrap();
    home
}

fn exec_disk(home: &Sandbox) -> PathBuf {
    let index = home.expect(&Step::new("node", Action::Output, 0));
    let output = home.run(PERSIST);
    assert!(output.status.success(), "{output:?}");
    PathBuf::from(
        home.call(index).bridge["sandbox"]["rootDiskPath"]
            .as_str()
            .unwrap(),
    )
}

pub fn sandbox_options(root: &std::path::Path) -> Value {
    let mut options = json!({"imagePath":root.join("image"),"vmm":"qemu","accel":"kvm"});
    if cfg!(target_arch = "x86_64") {
        options["cpu"] = json!("host,vmx=off,svm=off");
    }
    options
}

pub fn task_env() -> Value {
    json!({
        "PATH": PATH, "AGENTBOX_OUT": "/data/out", "IS_SANDBOX": "1",
        "GIT_CONFIG_NOSYSTEM":"1", "GIT_CONFIG_GLOBAL":"/dev/null",
        "GIT_AUTHOR_NAME":"Agentbox", "GIT_AUTHOR_EMAIL":"agentbox@localhost",
        "GIT_COMMITTER_NAME":"Agentbox", "GIT_COMMITTER_EMAIL":"agentbox@localhost",
        "GIT_CONFIG_COUNT":"3", "GIT_CONFIG_KEY_0":"safe.directory",
        "GIT_CONFIG_VALUE_0":"/data/project", "GIT_CONFIG_KEY_1":"core.hooksPath",
        "GIT_CONFIG_VALUE_1":"/dev/null", "GIT_CONFIG_KEY_2":"commit.gpgSign",
        "GIT_CONFIG_VALUE_2":"false"
    })
}
