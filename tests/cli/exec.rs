//! Gondolin CLI argument routing and host environment isolation.

use super::{agentbox_command, assert_command_failure, run_agentbox, setup};
use rustix::fs::{FlockOperation, flock};
use serde::Deserialize;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

const ARGS: &[&str] = &[
    "exec", "--sdk", "sdk.mjs", "--image", "image", "run", "--", "printf", "a b",
];

#[derive(Deserialize)]
struct Request {
    command: Vec<String>,
    output: PathBuf,
    source: Option<PathBuf>,
    checkout: Option<PathBuf>,
    references: Vec<(String, PathBuf)>,
    memory_gib: Option<u16>,
    cpus: Option<u16>,
    disk: Option<PathBuf>,
}

#[test]
fn exec_sends_validated_settings_to_a_clean_node_process() {
    let home = setup();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    let project = root.join("run/project");
    fs::create_dir_all(project.join(".git/hooks")).unwrap();
    fs::write(project.join(".git/config"), "").unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    let node = root.join("node");
    fs::write(
        &node,
        "#!/bin/sh\nset -eu\ntest -z \"${GH_TOKEN+x}${SSH_AUTH_SOCK+x}\"\nprintf '%s' \"$5\"\nexit 23\n",
    )
    .unwrap();
    fs::set_permissions(&node, fs::Permissions::from_mode(0o700)).unwrap();

    for (mode, source, checkout) in [
        ("copy", Some(&project), None),
        ("host", None, Some(&project)),
    ] {
        fs::write(
            root.join("run/run.toml"),
            format!(
                "agent = 'codex'\n[workspace]\npath = 'project'\nmode = '{mode}'\nreferences.docs = '../docs'\n[limits]\nmemory_gib = 2\ncpus = 1\n"
            ),
        )
        .unwrap();
        let output = agentbox_command(&home, ARGS)
            .env("GH_TOKEN", "synthetic-token")
            .env("SSH_AUTH_SOCK", "synthetic-socket")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(23), "{mode}: {output:?}");
        let request: Request = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(request.command, ["printf", "a b"], "{mode}");
        assert_eq!(request.output, root.join("run/out"), "{mode}");
        assert_eq!(request.source.as_ref(), source, "{mode}");
        assert_eq!(request.checkout.as_ref(), checkout, "{mode}");
        assert_eq!(
            request.references,
            [("docs".into(), root.join("docs"))],
            "{mode}"
        );
        assert_eq!(request.memory_gib, Some(2), "{mode}");
        assert_eq!(request.cpus, Some(1), "{mode}");
        assert_eq!(request.disk, None, "{mode}");
    }
}

#[test]
fn exec_rejects_settings_it_cannot_apply() {
    let home = setup();
    for limits in [
        "[limits]\nmemory_gib = 2\nswap_gib = 1\n",
        "[limits]\npids = 16\n",
        "[devices]\nkvm = true\n",
    ] {
        fs::write(
            home.path().join("run/run.toml"),
            format!("agent = 'codex'\n{limits}"),
        )
        .unwrap();
        let output = run_agentbox(&home, ARGS);
        assert_eq!(
            assert_command_failure(&output).trim_end(),
            "Gondolin exec cannot apply configured swap, process limits or nested KVM",
            "{limits}"
        );
    }
}

#[test]
fn exec_reports_a_signalled_bridge() {
    let home = setup();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(root.join("run/run.toml"), "agent = 'codex'\n").unwrap();
    let node = root.join("node");
    fs::write(&node, "#!/bin/sh\nkill -TERM $$\n").unwrap();
    fs::set_permissions(&node, fs::Permissions::from_mode(0o700)).unwrap();

    let output = run_agentbox(&home, ARGS);
    assert_eq!(output.status.code(), Some(143), "{output:?}");
}

#[test]
fn exec_keeps_a_stable_disk_and_excludes_concurrent_use() {
    let home = setup();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(root.join("run/run.toml"), "agent = 'codex'\n").unwrap();
    let node = root.join("node");
    fs::write(
        &node,
        "#!/bin/sh\nfor fd in /proc/$$/fd/*; do\n  case $(/usr/bin/readlink \"$fd\") in\n    *.lock) exit 24;;\n  esac\ndone\nprintf '%s' \"$5\"\n",
    )
    .unwrap();
    fs::set_permissions(&node, fs::Permissions::from_mode(0o700)).unwrap();
    let mut args = ARGS.to_vec();
    args.insert(1, "--persist");

    let run = || run_agentbox(&home, &args);
    let disk = |output: std::process::Output| {
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Request>(&output.stdout)
            .unwrap()
            .disk
            .unwrap()
    };
    let path = disk(run());
    assert!(path.starts_with(root.join("run/.agentbox-gondolin")));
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
    let home = setup();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::create_dir_all(root.join("run/.agentbox-gondolin/input")).unwrap();
    fs::write(
        root.join("run/run.toml"),
        "agent = 'codex'\n[workspace.references]\nstate = '.agentbox-gondolin/input'\n",
    )
    .unwrap();
    let mut args = ARGS.to_vec();
    args.insert(1, "--persist");
    let output = run_agentbox(&home, &args);
    assert!(
        assert_command_failure(&output).contains("Gondolin state directory overlaps a guest mount")
    );
}

#[test]
fn exec_rejects_workspaces_inside_private_state() {
    let home = setup();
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
            format!("agent = 'codex'\n[workspace]\nmode = '{mode}'\npath = '.agentbox-gondolin/project'\n"),
        )
        .unwrap();
        let output = run_agentbox(&home, ARGS);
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
    let home = setup();
    let root = home.path();
    let state = root.join("run/.agentbox-gondolin");
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(root.join("run/run.toml"), "agent = 'codex'\n").unwrap();
    let mut args = ARGS.to_vec();
    args.insert(1, "--persist");
    let run = || run_agentbox(&home, &args);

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
    #[derive(Deserialize)]
    struct LoginRequest {
        command: Vec<String>,
        output: Option<PathBuf>,
        source: Option<PathBuf>,
        checkout: Option<PathBuf>,
        references: Vec<(String, PathBuf)>,
        disk: Option<PathBuf>,
        login_environment: Option<String>,
    }

    let home = setup();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(
        root.join("run/run.toml"),
        "agent = 'codex'\nworkspace.path = 'project'\n[limits]\nmemory_gib = 2\nswap_gib = 0\n",
    )
    .unwrap();
    let node = root.join("node");
    fs::write(&node, "#!/bin/sh\nprintf '%s' \"$5\"\n").unwrap();
    fs::set_permissions(&node, fs::Permissions::from_mode(0o700)).unwrap();

    let output = run_agentbox(
        &home,
        &["login", "run", "--vm-sdk", "sdk.mjs", "--vm-image", "image"],
    );
    assert!(output.status.success(), "{output:?}");
    let request: LoginRequest = serde_json::from_slice(&output.stdout).unwrap();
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
    assert!(
        request
            .login_environment
            .unwrap()
            .contains("unset OPENAI_API_KEY")
    );
    assert!(!root.join("run/out").exists());
}

#[test]
fn login_in_a_vm_rejects_unsupported_limits() {
    let home = setup();
    for limits in [
        "[limits]\nmemory_gib = 2\nswap_gib = 1\n",
        "[limits]\npids = 16\n",
    ] {
        fs::write(
            home.path().join("run/run.toml"),
            format!("agent = 'codex'\n{limits}"),
        )
        .unwrap();
        let output = run_agentbox(
            &home,
            &["login", "run", "--vm-sdk", "sdk.mjs", "--vm-image", "image"],
        );
        assert!(
            assert_command_failure(&output)
                .contains("cannot apply configured swap, process limits"),
            "{limits}"
        );
    }
}
