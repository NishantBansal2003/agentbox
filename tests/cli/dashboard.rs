//! Exercise dashboard startup errors without connecting to a live dashboard.

use crate::common::{Sandbox, WAIT, assert_command_failure};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn dashboard_missing_run() {
    let home = Sandbox::new();
    let output = home.run(&["dashboard", "run"]);
    assert_eq!(
        assert_command_failure(&output),
        "no retained Gondolin run for this task\n"
    );
}

#[test]
fn dashboard_requires_a_registry_location_at_startup() {
    let home = Sandbox::new();
    let output = home
        .command(&["dashboard"])
        .env_remove("HOME")
        .env_remove("XDG_STATE_HOME")
        .output()
        .unwrap();
    assert_eq!(
        assert_command_failure(&output),
        "no host state directory is configured\n"
    );
}

#[test]
fn dashboard_listener_unavailable() {
    // A concurrent test can release the port before the child binds.
    // Retry that race once after reaping the unexpected listener.
    const ATTEMPTS: usize = 2;
    let home = Sandbox::new();
    for _ in 0..ATTEMPTS {
        let listener = match TcpListener::bind("127.0.0.1:8765") {
            Ok(listener) => Some(listener),
            Err(error) if error.kind() == ErrorKind::AddrInUse => None,
            Err(error) => panic!("cannot reserve dashboard address: {error}"),
        };
        let mut child = home
            .command(&["dashboard"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() && start.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(5));
        }
        if child.try_wait().unwrap().is_none() {
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(listener.is_none(), "dashboard ignored the occupied port");
            continue;
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            assert_command_failure(&output)
                .starts_with("cannot serve dashboard at 127.0.0.1:8765: ")
        );
        return;
    }
    panic!("dashboard did not report the occupied port");
}
