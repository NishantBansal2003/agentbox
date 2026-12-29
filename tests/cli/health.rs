//! Check Gondolin run status transitions.

use super::runs::{assert_success, fixture};
use crate::common::{Sandbox, assert_command_failure};
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;

/// Public JSON fields checked by the health command tests.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    /// Overall run state.
    phase: String,
    /// Last recorded bridge exit code, if available.
    exit_code: Option<u8>,
    /// Text read from the task's blocker file.
    blocker: Option<String>,
    /// Most recent guest supervisor phase.
    activity: Option<String>,
    /// Retry timestamp in Unix seconds.
    retry_at: Option<u64>,
}

#[test]
fn health_requires_a_retained_run() {
    let home = Sandbox::new();
    let output = home.run(&["health", "run", "--json"]);
    assert_eq!(
        assert_command_failure(&output),
        "no retained Gondolin run for this task\n"
    );
}

#[test]
fn health_reports_running_and_stopped_workers() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    let status = || {
        let output = home.run(&["health", "run", "--json"]);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Status>(&output.stdout).unwrap()
    };
    let running = status();
    assert_eq!(running.phase, "running");
    assert_eq!(running.exit_code, None);
    assert_success(&home, &["stop", "run"]);
    let stopped = status();
    assert_eq!(stopped.phase, "stopped");
    assert_eq!(stopped.exit_code, Some(143));
}

#[test]
fn health_and_stop_work_with_an_unreadable_plan() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    fs::write(
        home.path().join("run/.agentbox-gondolin/run/launch.json"),
        "{",
    )
    .unwrap();
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/out/DONE"), "").unwrap();
    fs::write(home.path().join("run/out/BLOCKERS.md"), "note").unwrap();
    let health = home.run(&["health", "run"]);
    assert_eq!(health.status.code(), Some(0), "{health:?}");
    assert_eq!(
        health.stdout,
        b"phase: done\nexit code: 143\nblocker: note\n"
    );
}

#[test]
fn health_does_not_follow_blocker_symlinks() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let root = home.path();
    fs::write(root.join("private"), "fixture credential").unwrap();
    std::os::unix::fs::symlink(root.join("private"), root.join("run/out/BLOCKERS.md")).unwrap();
    let output = home.run(&["health", "run", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Status>(&output.stdout)
            .unwrap()
            .blocker,
        None
    );
}

#[test]
fn health_reports_a_blocker_and_latest_supervisor_activity() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let task = home.path().join("run");
    fs::write(task.join("out/BLOCKERS.md"), "fixture\nblocker\u{1b}").unwrap();
    fs::write(
        task.join(".agentbox-gondolin/run/output.log"),
        concat!(
            "{\"agentbox\":\"running\",\"agent\":\"claude\",\"turn\":1,\"turns\":8}\n",
            "{\"agentbox\":\"waiting_for_limit\",\"until\":12345}\n",
            "[\"done\"]\n",
        ),
    )
    .unwrap();
    let output = home.run(&["health", "run", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let status: Status = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status.blocker.as_deref(), Some("fixture\nblocker"));
    assert_eq!(status.activity.as_deref(), Some("waiting_for_limit"));
    assert_eq!(status.retry_at, Some(12345));
}

#[test]
fn health_reports_when_a_provider_sign_in_is_required() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let state = home.path().join("run/.agentbox-gondolin/run");
    fs::remove_file(state.join("stop")).unwrap();
    fs::write(state.join("exit"), "77").unwrap();
    let output = home.run(&["health", "run", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let status: Status = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status.phase, "login-required");
}

#[test]
fn health_prefers_running_then_done_then_stopped_over_login_required() {
    let home = fixture();
    let state = home.path().join("run/.agentbox-gondolin/run");
    let done = home.path().join("run/out/DONE");
    assert_success(&home, &["start", "run"]);
    fs::write(&done, []).unwrap();
    let status = || home.run(&["health", "run"]);
    assert_eq!(status().stdout, b"phase: running\n");
    assert_success(&home, &["stop", "run"]);
    fs::write(state.join("exit"), " 77\n").unwrap();
    assert_eq!(status().stdout, b"phase: done\nexit code: 77\n");
    fs::remove_file(done).unwrap();
    assert_eq!(status().stdout, b"phase: stopped\nexit code: 77\n");
}

#[test]
fn health_exit_code_bounds() {
    let home = Sandbox::new();
    let state = retained_run(&home);
    let status = || home.run(&["health", "run"]);
    for value in ["", "256", "-1", "7x"] {
        fs::write(state.join("exit"), value).unwrap();
        assert_eq!(
            assert_command_failure(&status()),
            "invalid VM exit status\n",
            "{value:?}"
        );
    }
    fs::write(state.join("exit"), "255").unwrap();
    assert_eq!(status().stdout, b"phase: exited\nexit code: 255\n");
}

#[test]
fn health_without_exit_record_or_output_directory() {
    let home = Sandbox::new();
    retained_run(&home);
    let output = home.run(&["health", "run", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stderr, b"");
    assert_eq!(
        output.stdout,
        b"{\"phase\":\"exited\",\"exit_code\":null,\"activity\":null,\
          \"retry_at\":null,\"blocker\":null}\n"
    );
}

#[test]
fn health_reports_missing_log() {
    let home = Sandbox::new();
    let state = retained_run(&home);
    fs::remove_file(state.join("output.log")).unwrap();
    assert_eq!(
        assert_command_failure(&home.run(&["health", "run"])),
        format!(
            "{}\n",
            fs_err::File::open(state.join("output.log")).unwrap_err()
        )
    );
}

#[test]
fn health_reports_an_unreadable_exit_record() {
    let home = Sandbox::new();
    let exit = retained_run(&home).join("exit");
    fs::create_dir(&exit).unwrap();
    let error = fs_err::read_to_string(exit).unwrap_err();
    assert_eq!(
        assert_command_failure(&home.run(&["health", "run"])),
        format!("{error}\n")
    );
}

#[test]
fn health_reports_an_obstructed_worker_lock() {
    let home = Sandbox::new();
    let lock = retained_run(&home).join("worker.lock");
    fs::create_dir(&lock).unwrap();
    let error = fs::OpenOptions::new().write(true).open(&lock).unwrap_err();
    assert_eq!(
        assert_command_failure(&home.run(&["health", "run"])),
        format!("cannot open lock {}: {error}\n", lock.display())
    );
}

#[test]
fn health_reports_stdout_failure() {
    let home = Sandbox::new();
    retained_run(&home);
    for args in [&["health", "run"][..], &["health", "run", "--json"]] {
        let full = fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let output = home.command(args).stdout(full).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            output
                .stderr
                .starts_with(b"ERROR [agentbox] cannot write to stdout: "),
            "{args:?}: {output:?}"
        );
    }
}

#[test]
fn health_reads_only_the_log_tail_and_blocker_prefix() {
    const LOG_BYTES: usize = 131_072;
    const BLOCKER_BYTES: usize = 16_384;
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let task = home.path().join("run");
    let mut blocker = vec![b'x'; BLOCKER_BYTES - 2];
    blocker.extend_from_slice(b"\t\xffoutside");
    fs::write(task.join("out/BLOCKERS.md"), blocker).unwrap();
    let mut log = b"{\"agentbox\":\"retry\",\"until\":42}\nnot JSON\n".to_vec();
    log.resize(LOG_BYTES, b'x');
    for activity in ["activity: retry\nretry at: 42\n", ""] {
        fs::write(task.join(".agentbox-gondolin/run/output.log"), &log).unwrap();
        let output = home.run(&["health", "run"]);
        assert_eq!(output.status.code(), Some(0), "{activity:?}");
        assert_eq!(output.stderr, b"", "{activity:?}");
        let text = "x".repeat(BLOCKER_BYTES - 2);
        assert_eq!(
            output.stdout,
            format!("phase: stopped\nexit code: 143\n{activity}blocker: {text}\t�\n").as_bytes(),
            "{activity:?}"
        );
        log.push(b'x');
    }
}

fn retained_run(home: &Sandbox) -> PathBuf {
    let state = home.path().join("run/.agentbox-gondolin/run");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("launch.json"), "{}").unwrap();
    fs::write(state.join("output.log"), []).unwrap();
    state
}
