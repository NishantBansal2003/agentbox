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
    let task = home.path().join("run");
    for expected in [
        "<title>run · Stopped</title>".to_owned(),
        "<div class=top><h2>run</h2><span class=\"phase stopped\">Stopped</span>".to_owned(),
        format!(
            "<p class=state><b>Stopped.</b></p><dl class=steps><dt>Continue</dt><dd><code \
             class=copy>agentbox resume {}</code></dd></dl>",
            task.display()
        ),
    ] {
        assert!(html.contains(&expected), "{expected} missing from {html}");
    }
}

#[test]
fn dashboard_highlights_a_blocker() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/out/BLOCKERS.md"), "needs <a> key").unwrap();
    let html = dashboard_page(&home);
    assert!(
        html.contains("<div class=alert><b>Blocker</b><pre>needs &lt;a&gt; key</pre></div>"),
        "{html}"
    );
}

#[test]
fn dashboard_tells_how_to_continue_an_exited_run() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let task = home.path().join("run");
    let state = task.join(".agentbox-gondolin/run");
    fs::remove_file(state.join("stop")).unwrap();
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(state.join("output.log"))
        .unwrap();
    writeln!(
        log,
        r#"{{"type":"result","is_error":true,"result":"API Error: 502 dns lookup failed"}}"#
    )
    .unwrap();
    writeln!(log, "Gondolin execution failed: <vm> exited").unwrap();
    let path = task.display();
    for (code, expected) in [
        (
            "77",
            format!(
                "<b>The agent's sign-in has expired.</b></p><dl class=steps><dt>Sign in</dt><dd>\
                 <code class=copy>agentbox login {path}</code></dd><dt>Continue</dt>"
            ),
        ),
        (
            "75",
            "<b>Stopped after its last allowed turn without finishing.</b>".to_owned(),
        ),
        (
            "1",
            format!(
                "<b>Exited with code 1.</b></p><div class=problems><div><span class=label>Last \
                 turn failed</span><div><code>API Error: 502 dns lookup failed</code></div></div>\
                 <div><span class=label>Sandbox's last message</span><div><code>Gondolin \
                 execution failed: &lt;vm&gt; exited</code></div></div></div><dl class=steps>\
                 <dt>Read the log</dt><dd><code class=copy>agentbox logs {path}</code></dd><dt>\
                 Continue</dt><dd><code class=copy>agentbox resume {path}</code></dd></dl>"
            ),
        ),
    ] {
        fs::write(state.join("exit"), code).unwrap();
        let html = dashboard_page(&home);
        assert!(
            html.contains(&expected),
            "{code}: {expected} missing from {html}"
        );
    }
}

#[test]
fn dashboard_shows_progress() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/out/PROGRESS.md"), "unit 01 <done>\n").unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("<h3>Progress</h3>"), "{html}");
    assert!(
        html.contains("<li><time></time><span>unit 01 &lt;done&gt;</span></li>"),
        "{html}"
    );
}

#[test]
fn dashboard_shows_vm_use_only_while_running() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    let running = dashboard_page(&home);
    assert_success(&home, &["stop", "run"]);
    let stopped = dashboard_page(&home);
    let vm = "<div class=card><h3>VM</h3>";
    assert!(running.contains(vm), "{running}");
    assert!(!stopped.contains(vm), "{stopped}");
}

#[test]
fn dashboard_refreshes_without_closing_expanded_parts() {
    let home = setup();
    let html = dashboard_page(&home);
    for expected in [
        "<noscript><meta http-equiv=refresh content=3></noscript>",
        "for (const d of page.querySelectorAll('details')) d.open = open.has(key(d));",
        "document.body.replaceWith(page.body);",
        "if (!getSelection().isCollapsed) return;",
        "if (top) box.scrollTop = top;",
        "<p id=offline>",
        "<footer>Page updated ",
        " · times in Asia/Kolkata</footer>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
    assert_eq!(html.matches("http-equiv=refresh").count(), 1, "{html}");
}

#[test]
fn dashboard_handles_a_missing_registry() {
    let home = setup();
    let html = dashboard_page(&home);
    assert!(html.contains("<title>Agentbox</title>"), "{html}");
    assert!(html.contains("No retained runs"), "{html}");
}

fn dashboard_page(home: &tempfile::TempDir) -> String {
    // Only one fixture can bind the production loopback address at once.
    static LISTENER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _listener = LISTENER.lock().unwrap();
    // A fixed time zone shows that the page uses the machine's.
    let mut dashboard = agentbox_command(home, &["dashboard"])
        .env("TZ", "Asia/Kolkata")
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
