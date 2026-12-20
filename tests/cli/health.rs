//! Check Gondolin run status transitions.

use super::runs::{assert_success, fixture};
use super::{assert_command_failure, run_agentbox, setup};
use serde::Deserialize;

/// Public JSON fields checked by the health command tests.
#[derive(Deserialize)]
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
    let home = setup();
    let output = run_agentbox(&home, &["health", "run", "--json"]);
    assert!(assert_command_failure(&output).contains("no retained Gondolin run"));
}

#[test]
fn health_reports_running_and_stopped_workers() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    let status = || {
        let output = run_agentbox(&home, &["health", "run", "--json"]);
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
fn health_does_not_follow_blocker_symlinks() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let root = home.path();
    std::fs::write(root.join("private"), "fixture credential").unwrap();
    std::os::unix::fs::symlink(root.join("private"), root.join("run/out/BLOCKERS.md")).unwrap();
    let output = run_agentbox(&home, &["health", "run", "--json"]);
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
    std::fs::write(task.join("out/BLOCKERS.md"), "fixture\nblocker\u{1b}").unwrap();
    std::fs::write(
        task.join(".agentbox-gondolin/run/output.log"),
        concat!(
            "{\"agentbox\":\"running\"}\n",
            "{\"agentbox\":\"waiting_for_limit\",\"until\":12345}\n",
        ),
    )
    .unwrap();
    let output = run_agentbox(&home, &["health", "run", "--json"]);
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
    std::fs::remove_file(state.join("stop")).unwrap();
    std::fs::write(state.join("exit"), "77").unwrap();
    let output = run_agentbox(&home, &["health", "run", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let status: Status = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status.phase, "login-required");
}
