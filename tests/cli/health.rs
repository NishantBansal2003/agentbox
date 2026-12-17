//! Sandbox health reports backed by a fake Docker executable.

use super::{failure, run, setup};
use serde_json::Value;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use tempfile::TempDir;

#[test]
fn health_missing_container_is_an_error() {
    let home = setup();
    let output = run(&home, &["health", "run"]);
    assert!(failure(&output).contains("cannot inspect run"));
}

#[test]
fn health_reports_docker_state_error() {
    let home = fixture(
        r#"{"Status":"exited","ExitCode":1,"Error":"cannot mount workspace"}"#,
        "logs) exit 0 ;;",
    );
    let data = report(&home);
    assert!(has(&data, "docker-error"));
    let text = run(&home, &["health", "run"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("Docker error cannot mount workspace"));
}

#[test]
fn health_maps_exited_task_phase() {
    for (exit_code, phase) in [(1, "failed"), (75, "incomplete")] {
        let state = format!(r#"{{"Status":"exited","ExitCode":{exit_code}}}"#);
        let home = fixture(&state, "logs) exit 0 ;;");
        let data = report(&home);
        assert_eq!(data["phase"], phase, "{exit_code}");
    }
}

#[test]
fn health_reports_active_blocker() {
    let home = fixture(r#"{"Status":"exited","ExitCode":75}"#, "logs) exit 0 ;;");
    let out = home.path().join("run/out");
    fs::create_dir(&out).unwrap();
    fs::write(
        out.join("BLOCKERS.md"),
        "Nested sandbox: namespace permission denied.\n",
    )
    .unwrap();
    let data = report(&home);
    assert_eq!(
        data["blockers"],
        "Nested sandbox: namespace permission denied."
    );
    assert!(has(&data, "task-blocker"));
}

#[test]
fn health_rejects_symlinked_blocker() {
    let home = fixture(r#"{"Status":"exited","ExitCode":75}"#, "logs) exit 0 ;;");
    let out = home.path().join("run/out");
    fs::create_dir(&out).unwrap();
    symlink("../PROMPT.md", out.join("BLOCKERS.md")).unwrap();
    let data = report(&home);
    assert!(data["blockers"].is_null());
    assert!(has(&data, "evidence-unavailable"));
}

#[test]
fn health_rejects_symlinked_output_directory() {
    let home = fixture(r#"{"Status":"exited","ExitCode":75}"#, "logs) exit 0 ;;");
    let dir = home.path().join("run");
    fs::write(
        dir.join("project/BLOCKERS.md"),
        "outside the output directory",
    )
    .unwrap();
    symlink("project", dir.join("out")).unwrap();
    let data = report(&home);
    assert!(data["blockers"].is_null());
    assert!(has(&data, "evidence-unavailable"));
}

#[test]
fn health_samples_resources_only_while_running() {
    let home = fixture(
        r#"{"Status":"exited","ExitCode":0}"#,
        r#"logs) exit 0 ;;
        stats) echo '{"CPUPerc":"1%","MemPerc":"20%","MemUsage":"2GiB / 10GiB","PIDs":"3"}' ;;"#,
    );
    let data = report(&home);
    assert!(data["resources"].is_null(), "{data}");
}

#[test]
fn health_memory_pressure() {
    let home = fixture(
        r#"{"Status":"running"}"#,
        r#"logs) exit 0 ;;
        stats) echo '{"CPUPerc":"1.0%","MemPerc":"95%","MemUsage":"950MiB / 1GiB","PIDs":"3"}' ;;"#,
    );
    let data = report(&home);
    assert_eq!(data["resources"]["memory_percent"], "95%");
    assert!(has(&data, "memory-pressure"));
}

#[test]
fn health_bounds_oversized_resource_output() {
    let home = fixture(
        r#"{"Status":"running"}"#,
        "logs) exit 0 ;;\n        stats) printf '%*s' 1048577 '' ;;",
    );
    let data = report(&home);
    assert!(data["resources"].is_null());
    assert!(
        data["findings"].as_array().unwrap().iter().any(|finding| {
            finding["detail"]
                == "Resource sample unavailable (Docker probe output exceeded the limit)"
        }),
        "{data}"
    );
}

#[test]
fn health_waits_through_active_quota() {
    let home = fixture(
        r#"{"Status":"running"}"#,
        r#"logs) if [ "$2" = '--timestamps' ]; then
            echo '2026-01-01T00:00:00Z {"agentbox":"waiting_for_limit","until":4000000000}'
        fi ;;
        stats) echo '{"CPUPerc":"0%","MemPerc":"20%","MemUsage":"2GiB / 10GiB","PIDs":"3"}' ;;"#,
    );
    let data = report(&home);
    assert_eq!(data["retry_at_unix_seconds"], 4_000_000_000u64);
    assert!(has(&data, "quota"));
    assert!(!has(&data, "possible-stall"));
    let text = run(&home, &["health", "run"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("Retry in "));
}

#[test]
fn health_recent_progress_suppresses_stall_warning() {
    let home = fixture(
        r#"{"Status":"running"}"#,
        r#"logs) if [ "$2" = '--timestamps' ]; then
            echo '2026-01-01T00:00:00Z {"type":"thread.started"}'
        fi ;;
        stats) echo '{"CPUPerc":"0%","MemPerc":"20%","MemUsage":"2GiB / 10GiB","PIDs":"3"}' ;;"#,
    );
    let out = home.path().join("run/out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("PROGRESS.md"), "Build is still running.").unwrap();
    let data = report(&home);
    assert!(data["progress_modified_unix_seconds"].is_u64());
    assert!(!has(&data, "possible-stall"));
}

#[test]
fn health_warns_about_log_and_progress_silence() {
    let home = fixture(
        r#"{"Status":"running"}"#,
        r#"logs) if [ "$2" = '--timestamps' ]; then
            echo '2026-01-01T00:00:00Z {"type":"thread.started"}'
            echo '2026-01-01T00:00:01Z {"other":"not an agent event"}'
        fi ;;
        stats) echo '{"CPUPerc":"0%","MemPerc":"20%","MemUsage":"2GiB / 10GiB","PIDs":"3"}' ;;"#,
    );
    let data = report(&home);
    assert_eq!(data["last_agent_output_at"], "2026-01-01T00:00:00Z");
    assert!(has(&data, "possible-stall"));
}

#[test]
fn health_recent_stderr_suppresses_stall_warning() {
    let home = fixture(
        r#"{"Status":"running"}"#,
        r#"logs) if [ "$2" = '--timestamps' ]; then
            echo '2026-01-01T00:00:00Z {"type":"thread.started"}'
        else
            echo 'build output' >&2
        fi ;;
        stats) echo '{"CPUPerc":"0%","MemPerc":"20%","MemUsage":"2GiB / 10GiB","PIDs":"3"}' ;;"#,
    );
    assert!(!has(&report(&home), "possible-stall"));
}

#[test]
fn health_failed_recent_log_probe_is_not_stall_evidence() {
    let home = fixture(
        r#"{"Status":"running"}"#,
        r#"logs) if [ "$2" = '--timestamps' ]; then
            echo '2026-01-01T00:00:00Z {"type":"thread.started"}'
        else
            exit 1
        fi ;;
        stats) echo '{"CPUPerc":"0%","MemPerc":"20%","MemUsage":"2GiB / 10GiB","PIDs":"3"}' ;;"#,
    );
    let data = report(&home);
    assert!(has(&data, "evidence-unavailable"));
    assert!(!has(&data, "possible-stall"));
}

#[test]
fn health_uses_stderr_only_history_as_activity_evidence() {
    let home = fixture(
        r#"{"Status":"running"}"#,
        r#"logs) if [ "$2" = '--timestamps' ]; then
            echo '2026-01-01T00:00:00Z previous build output' >&2
        fi ;;
        stats) echo '{"CPUPerc":"0%","MemPerc":"20%","MemUsage":"2GiB / 10GiB","PIDs":"3"}' ;;"#,
    );
    let data = report(&home);
    assert!(has(&data, "possible-stall"));
    assert!(!has(&data, "activity-unavailable"));
}

#[test]
fn health_confirmed_oom() {
    let home = fixture(
        r#"{"Status":"exited","ExitCode":137,"OOMKilled":true}"#,
        "logs) exit 0 ;;",
    );
    let data = report(&home);
    assert_eq!(data["phase"], "out-of-memory");
    assert!(has(&data, "out-of-memory"));
}

#[test]
fn health_running_with_oom_event() {
    let home = fixture(
        r#"{"Status":"running","StartedAt":"2026-01-01T00:00:00Z"}"#,
        r#"logs) exit 0 ;;
        stats) echo '{"CPUPerc":"1.0%","MemPerc":"20%","MemUsage":"2GiB / 10GiB","PIDs":"3"}' ;;
        events) [ "$6" = '--filter' ] && [ "$7" = 'container=run-id' ] && [ "$9" = 'event=oom' ] && [ "$5" -gt 1000000000 ] && echo 'oom' ;;"#,
    );
    let data = report(&home);
    assert_eq!(data["phase"], "running");
    assert!(has(&data, "out-of-memory"), "{data}");
}

#[test]
fn health_sigkill_without_oom_evidence() {
    let home = fixture(r#"{"Status":"exited","ExitCode":137}"#, "logs) exit 0 ;;");
    let data = report(&home);
    assert_eq!(data["phase"], "interrupted");
    assert!(!has(&data, "out-of-memory"));
}

#[test]
fn health_reports_login_from_exit_code_without_logs() {
    let home = fixture(r#"{"Status":"exited","ExitCode":77}"#, "logs) exit 0 ;;");
    assert!(has(&report(&home), "login-required"));
}

#[test]
fn health_reports_quota_from_exit_code_without_logs() {
    let home = fixture(r#"{"Status":"exited","ExitCode":76}"#, "logs) exit 0 ;;");
    assert!(has(&report(&home), "quota"));
}

#[test]
fn health_keeps_timeout_reason() {
    let home = fixture(
        r#"{"Status":"exited","ExitCode":1}"#,
        r#"logs)
            echo '2026-01-01T00:00:00Z {"agentbox":"turn_timeout"}'
            echo '2026-01-01T00:01:00Z {"agentbox":"retry","until":1767225800}' ;;"#,
    );
    assert!(has(&report(&home), "turn-timeout"));
}

/// Fake a matching container inspection and let each test define its probes.
fn fixture(state: &str, probes: &str) -> TempDir {
    let home = setup();
    let docker = home.path().join("docker");
    let script = format!(
        r#"#!/bin/sh
case "$1" in
    container) printf '{{"id":"run-id","owner":"%s","agent":"codex","title":"task","state":{state}}}\n' "$5" ;;
    {probes}
    *) exit 1 ;;
esac
"#
    );
    fs::write(&docker, script).unwrap();
    fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
    home
}

/// Require successful health output before checking its findings.
fn report(home: &TempDir) -> Value {
    let output = run(home, &["health", "run", "--json"]);
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn has(report: &Value, kind: &str) -> bool {
    report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|finding| finding["kind"] == kind)
}
