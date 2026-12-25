//! Manage retained Gondolin runs through the public CLI.

use super::{agentbox_command, assert_command_failure, run_agentbox, setup};
use serde::Deserialize;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn start_stop_and_resume_reuse_the_saved_plan() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert!(
        home.path()
            .join("run/.agentbox-gondolin/run/ready")
            .is_file()
    );
    assert!(
        assert_command_failure(&run_agentbox(&home, &["start", "run"]))
            .contains("task already has a running VM")
    );
    assert_success(&home, &["stop", "run"]);
    assert_success(&home, &["resume", "run"]);
    assert_success(&home, &["stop", "run"]);
    let logs = run_agentbox(&home, &["logs", "run"]);
    assert!(logs.status.success(), "{logs:?}");
    assert_eq!(
        logs.stdout,
        b"fixture started\nfixture stopped\nfixture started\nfixture stopped\n"
    );
}

#[test]
fn start_reports_unavailable_resource_limits() {
    let home = fixture();
    let manifest = home.path().join("run/run.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    for limit in ["memory_gib = 1\nswap_gib = 1", "pids = 16"] {
        let without_limits = original.split("[limits]").next().unwrap();
        fs::write(&manifest, format!("{without_limits}\n[limits]\n{limit}\n")).unwrap();
        assert!(
            assert_command_failure(&run_agentbox(&home, &["start", "run"]))
                .contains("cannot apply configured swap, process limits"),
            "{limit}"
        );
    }
}

#[test]
fn log_follow_includes_output_written_while_running() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    let logs = |args: &[&str]| {
        agentbox_command(&home, args)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let initial = wait(logs(&["logs", "run"]));
    assert!(initial.status.success(), "{initial:?}");
    let mut follow = logs(&["logs", "--follow", "run"]);
    thread::sleep(Duration::from_millis(200));
    let early_exit = follow.try_wait().unwrap();
    assert_success(&home, &["stop", "run"]);
    assert_eq!(early_exit, None);
    let output = wait(follow);
    assert_eq!(output.stdout, b"fixture started\nfixture stopped\n");
}

#[test]
fn resume_applies_the_current_limits() {
    let home = fixture();
    set_limits(&home, "disk_gib = 40");
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    set_limits(&home, "memory_gib = 4\ncpus = 3\ndisk_gib = 64");
    assert_success(&home, &["resume", "run"]);
    assert_success(&home, &["stop", "run"]);
    assert_eq!(saved_limits(&home), [Some(4), Some(3), Some(64)]);
}

#[test]
fn resume_keeps_a_larger_disk() {
    let home = fixture();
    set_limits(&home, "disk_gib = 64");
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    for limits in ["disk_gib = 32", ""] {
        set_limits(&home, limits);
        assert_success(&home, &["resume", "run"]);
        assert_success(&home, &["stop", "run"]);
        assert_eq!(saved_limits(&home), [None, None, Some(64)], "{limits:?}");
    }
}

#[test]
fn resume_reports_an_invalid_manifest() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/run.toml"), "invalid").unwrap();
    let output = run_agentbox(&home, &["resume", "run"]);
    assert!(
        assert_command_failure(&output).contains("run.toml"),
        "{output:?}"
    );
    let logs = run_agentbox(&home, &["logs", "run"]);
    assert_eq!(logs.stdout, b"fixture started\nfixture stopped\n");
}

#[test]
fn resume_refuses_completed_runs() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/out/DONE"), "").unwrap();
    let output = run_agentbox(&home, &["resume", "run"]);
    assert!(
        assert_command_failure(&output).contains("only an unfinished, stopped VM can be resumed")
    );
}

#[test]
fn resume_reports_a_launch_plan_from_another_version() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(
        home.path().join("run/.agentbox-gondolin/run/launch.json"),
        "{}",
    )
    .unwrap();
    let output = run_agentbox(&home, &["resume", "run"]);
    assert!(
        assert_command_failure(&output).starts_with(
            "cannot read the saved launch plan; start a new task if another Agentbox \
             version started this run:"
        ),
        "{output:?}"
    );
}

#[test]
fn start_rejects_a_socket_in_shared_input() {
    let home = fixture();
    let _socket =
        std::os::unix::net::UnixListener::bind(home.path().join("run/project/input.sock")).unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert!(assert_command_failure(&output).contains("sandbox input contains a special file"));
}

pub fn fixture() -> TempDir {
    let home = setup();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(root.join("run/run.toml"), "agent = 'codex'\nworkspace.path = 'project'\n[gondolin]\nsdk = '../sdk.mjs'\nimage = '../image'\n[limits]\nmemory_gib = 1\nswap_gib = 0\n").unwrap();
    let node = root.join("node");
    fs::write(
        &node,
        r#"#!/usr/bin/python3
import json
import pathlib
import sys
import time

request = json.loads(sys.argv[5])
assert request["background"]["control"]
assert request["disk"]
assert "__supervise" in request["command"][2]
stop_marker = pathlib.Path(request["background"]["stop_marker"])
print("fixture started", flush=True)
while not stop_marker.exists():
    time.sleep(0.02)
print("fixture stopped", flush=True)
sys.exit(143)
"#,
    )
    .unwrap();
    fs::set_permissions(node, fs::Permissions::from_mode(0o700)).unwrap();
    home
}

fn set_limits(home: &TempDir, limits: &str) {
    let manifest = home.path().join("run/run.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    let without_limits = original.split("[limits]").next().unwrap();
    fs::write(&manifest, format!("{without_limits}[limits]\n{limits}\n")).unwrap();
}

fn saved_limits(home: &TempDir) -> [Option<u16>; 3] {
    #[derive(Deserialize)]
    struct Plan {
        memory_gib: Option<u16>,
        cpus: Option<u16>,
        disk_gib: Option<u16>,
    }
    let plan = fs::read(home.path().join("run/.agentbox-gondolin/run/launch.json")).unwrap();
    let plan: Plan = serde_json::from_slice(&plan).unwrap();
    [plan.memory_gib, plan.cpus, plan.disk_gib]
}

fn wait(mut child: Child) -> Output {
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() >= Duration::from_secs(3) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("CLI did not finish");
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

pub fn assert_success(home: &TempDir, args: &[&str]) {
    let result = run_agentbox(home, args);
    assert!(result.status.success(), "{args:?}: {result:?}");
}
