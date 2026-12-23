//! Check the dashboard reads retained VM status from the local registry.

use super::runs::{assert_success, fixture};
use super::{agentbox_command, assert_command_failure, run_agentbox, setup};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn dashboard_missing_run() {
    let home = setup();
    let output = run_agentbox(&home, &["dashboard", "run"]);
    assert!(assert_command_failure(&output).contains("no retained Gondolin run"));
}

#[test]
fn dashboard_lists_retained_runs() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let registry = home.path().join("state/agentbox/gondolin-runs");
    fs::write(registry.join("notes.txt"), "not a registry entry").unwrap();
    fs::create_dir(registry.join("ignored.json")).unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("phase: stopped"), "{html}");
}

#[test]
fn dashboard_highlights_a_blocker() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/out/BLOCKERS.md"), "needs <a> key").unwrap();
    let html = dashboard_page(&home);
    assert!(
        html.contains("<div class=blocker><b>Blocker</b><pre>needs &lt;a&gt; key</pre></div>"),
        "{html}"
    );
}

#[test]
fn dashboard_shows_progress() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/out/PROGRESS.md"), "unit 01 <done>\n").unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("<h3>Progress</h3>"), "{html}");
    assert!(html.contains("<pre>unit 01 &lt;done&gt;</pre>"), "{html}");
}

#[test]
fn dashboard_shows_vm_use_only_while_running() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    let running = dashboard_page(&home);
    assert_success(&home, &["stop", "run"]);
    let stopped = dashboard_page(&home);
    assert!(running.contains("<h3>VM</h3>"), "{running}");
    assert!(!stopped.contains("<h3>VM</h3>"), "{stopped}");
}

#[test]
fn dashboard_pauses_refresh_while_text_is_expanded() {
    let home = setup();
    let html = dashboard_page(&home);
    for expected in [
        "<noscript><meta http-equiv=refresh content=3></noscript>",
        "if (!document.querySelector('details[open]')) location.reload();",
        "<p id=paused class=note>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
    assert_eq!(html.matches("http-equiv=refresh").count(), 1, "{html}");
}

#[test]
fn dashboard_handles_a_missing_registry() {
    let home = setup();
    let html = dashboard_page(&home);
    assert!(html.contains("No retained runs"), "{html}");
}

fn dashboard_page(home: &tempfile::TempDir) -> String {
    // Only one fixture can bind the production loopback address at once.
    static LISTENER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _listener = LISTENER.lock().unwrap();
    let mut dashboard = agentbox_command(home, &["dashboard"])
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let html = loop {
        match TcpStream::connect("127.0.0.1:8765") {
            Ok(mut stream) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .write_all(
                        b"GET / HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                let mut body = String::new();
                stream.read_to_string(&mut body).unwrap();
                break body;
            }
            Err(_) if started.elapsed() < Duration::from_secs(3) => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                let _ = dashboard.kill();
                let _ = dashboard.wait();
                panic!("dashboard did not start: {err}");
            }
        }
    };
    dashboard.kill().unwrap();
    dashboard.wait().unwrap();
    html
}
