//! Exercise dashboard routes and pages and build shared test fixtures.

use super::summary::RunSummary;
use super::*;
use crate::runner::events::LogEvent;
use crate::vm::Request;
use std::fs;
use std::io::{self, Read, Write as _};
use std::net::TcpStream;
use std::thread;
use std::time::Duration;

/// Unix seconds of the time that the event fixtures carry.
pub const WRITTEN: u64 = 1_798_024_744;

#[test]
fn serve_rejects_other_routes_and_hosts() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let host = address.to_string();
    thread::scope(|scope| {
        scope.spawn(|| serve(&server, &Source::Registry(PathBuf::new()), &TimeZone::UTC));
        let responses = [
            ("POST /", host.as_str()),
            ("GET /?a", &host),
            ("GET /other", &host),
            ("GET /", "localhost"),
        ]
        .map(|(route, name)| request_page(address, route, name));
        server.unblock();
        for response in responses {
            let response = response.unwrap();
            assert!(response.starts_with("HTTP/1.1 404 "), "{response}");
            assert!(response.ends_with("\r\n\r\n"), "{response}");
        }
    });
}

#[test]
fn serve_lists_retained_runs() {
    let home = retained_run();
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
fn serve_drops_a_removed_registry_record() {
    let home = retained_run();
    fs::remove_file(home.path().join("state/agentbox/gondolin-runs/run.json")).unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("No retained runs"), "{html}");
    assert!(!html.contains("<h2>run</h2>"));
}

#[test]
fn serve_sorts_tasks_and_skips_stale_records() {
    let home = retained_run();
    let registry = home.path().join("state/agentbox/gondolin-runs");
    let broken = home.path().join("a<b>");
    let state = RunState::new(&broken.join(crate::vm::STATE_DIR));
    fs::create_dir_all(state.dir()).unwrap();
    fs::write(state.launch_plan(), "{").unwrap();
    fs::write(state.log(), []).unwrap();
    fs::create_dir(broken.join("out")).unwrap();
    fs::write(broken.join("out/PROGRESS.md"), "still here").unwrap();
    fs::write(broken.join("out/DONE"), "").unwrap();
    runs::write_json(&registry.join("z.json"), &broken).unwrap();
    runs::write_json(&registry.join("old.json"), &home.path().join("old")).unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("<title>Agentbox · 0 running</title>"));
    assert_eq!(html.matches("<section id=task-").count(), 2);
    let (first, second) = html.split_once("<section id=task-1>").unwrap();
    assert!(first.contains("<section id=task-0>"));
    assert!(first.contains("<h2>a&lt;b&gt;</h2>"));
    assert!(first.contains("Finished."));
    assert!(first.contains("still here"));
    assert!(first.contains("a&lt;b&gt;/out"));
    assert!(!first.contains("<dt>Task folder</dt>"));
    assert!(!first.contains("<h3>VM</h3>"));
    assert!(second.contains("<h2>run</h2>"));
}

#[test]
fn serve_reports_unreadable_registry() {
    let home = tempfile::tempdir().unwrap();
    let registry = home.path().join("state/agentbox/gondolin-runs");
    fs::create_dir_all(registry.parent().unwrap()).unwrap();
    fs::write(&registry, []).unwrap();
    let response = dashboard_response(&home);
    assert!(response.starts_with("HTTP/1.1 500 "));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let error = fs_err::read_dir(registry).unwrap_err();
    assert_eq!(body, format!("<p>{error}</p>"));
}

#[test]
fn serve_reports_corrupt_registry() {
    let home = retained_run();
    fs::write(
        home.path().join("state/agentbox/gondolin-runs/run.json"),
        "{",
    )
    .unwrap();
    let response = dashboard_response(&home);
    assert!(response.starts_with("HTTP/1.1 500 "));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let error = serde_json::from_str::<PathBuf>("{").unwrap_err();
    assert_eq!(
        body,
        format!("<p>cannot read the Agentbox run registry: {error}</p>")
    );
}

#[test]
fn serve_selected_task_survives_a_disconnected_client() {
    let home = retained_run();
    let task = home.path().join("run");
    fs::write(task.join("out/DONE"), []).unwrap();
    let source = DashboardArgs {
        task_dir: Some(task.join("../run")),
    }
    .source()
    .unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    write!(
        client,
        "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    drop(client);
    let response = thread::scope(|scope| {
        scope.spawn(|| serve(&server, &source, &TimeZone::UTC));
        let result = request_page(address, "GET /", &address.to_string());
        server.unblock();
        result.unwrap()
    });
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(response.contains("<title>run · Done</title>"));
    assert!(response.contains("<p class=state><b>Finished.</b></p>"));
    assert!(response.contains(&format!("<code class=copy>{}/out</code>", task.display())));
}

#[test]
fn serve_highlights_a_blocker() {
    let home = retained_run();
    fs::write(home.path().join("run/out/BLOCKERS.md"), "needs <a> key").unwrap();
    let html = dashboard_page(&home);
    assert!(
        html.contains("<div class=alert><b>Blocker</b><pre>needs &lt;a&gt; key</pre></div>"),
        "{html}"
    );
}

#[test]
fn serve_tells_how_to_continue_an_exited_run() {
    let home = retained_run();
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
fn serve_shows_progress() {
    let home = retained_run();
    fs::write(home.path().join("run/out/PROGRESS.md"), "unit 01 <done>\n").unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("<h3>Progress</h3>"), "{html}");
    assert!(
        html.contains("<li><time></time><span>unit 01 &lt;done&gt;</span></li>"),
        "{html}"
    );
}

#[test]
fn serve_shows_vm_use_only_while_running() {
    let home = retained_run();
    let state = RunState::of_task(&home.path().join("run")).unwrap();
    let lock = crate::vm::lock_path(&state.worker_lock()).unwrap();
    let running = dashboard_page(&home);
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::Unlock).unwrap();
    let stopped = dashboard_page(&home);
    let vm = "<div class=card><h3>VM</h3>";
    assert!(running.contains(vm), "{running}");
    assert!(!stopped.contains(vm), "{stopped}");
}

#[test]
fn serve_refreshes_without_closing_expanded_parts() {
    let home = tempfile::tempdir().unwrap();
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
fn serve_handles_a_missing_registry() {
    let home = tempfile::tempdir().unwrap();
    let html = dashboard_page(&home);
    assert!(html.contains("<title>Agentbox</title>"), "{html}");
    assert!(html.contains("No retained runs"), "{html}");
}

pub fn summarize(lines: &[String]) -> RunSummary {
    let mut summary = RunSummary::default();
    for line in lines {
        let event = LogEvent::parse(line.as_bytes()).unwrap_or_else(|| panic!("{line}"));
        summary.record_event(&event);
    }
    summary
}

pub fn tool_call(tool: &str, id: &str, input: &str) -> String {
    format!(
        r#"{{"type":"assistant","parent_tool_use_id":null,"timestamp":"2026-12-23T11:19:04.789Z","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"{tool}","input":{input}}}]}}}}"#
    )
}

pub fn subagent_call(parent: &str, id: &str) -> String {
    format!(
        r#"{{"type":"assistant","parent_tool_use_id":"{parent}","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Read","input":{{}}}}]}}}}"#
    )
}

pub fn tool_result(id: &str, content: &str) -> String {
    format!(
        r#"{{"type":"user","timestamp":"2026-12-23T11:20:04Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","is_error":true,"content":{content}}}]}}}}"#
    )
}

pub fn task_started(id: &str, kind: &str, description: &str) -> String {
    format!(
        r#"{{"type":"system","subtype":"task_started","task_id":"{id}","tool_use_id":"toolu_agent","task_type":"{kind}","description":"{description}","written_at":"2026-12-23T11:19:04.789Z"}}"#
    )
}

pub fn task_finished(id: &str, status: &str) -> String {
    format!(
        r#"{{"type":"system","subtype":"task_notification","task_id":"{id}","status":"{status}","written_at":"2026-12-23T11:30:00Z"}}"#
    )
}

pub fn failed_task(id: &str, written_at: &str) -> String {
    format!(
        r#"{{"type":"system","subtype":"task_notification","task_id":"{id}","status":"failed","summary":"limit hit","written_at":"{written_at}"}}"#
    )
}

pub fn plan(fields: &str) -> Request {
    let separator = if fields.is_empty() { "" } else { "," };
    serde_json::from_str(&format!(
        r#"{{"sdk":"/s","image":"/i","command":[],"login":false,"references":[],"host_path_references":[]{separator}{fields}}}"#
    ))
    .unwrap()
}

fn retained_run() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let task = home.path().join("run");
    let state = RunState::new(&task.join(crate::vm::STATE_DIR));
    fs::create_dir_all(state.dir()).unwrap();
    let mut request = plan("");
    request.output = Some(task.join("out"));
    request.disk = Some(task.join("disk.ext4"));
    fs::create_dir(task.join("out")).unwrap();
    runs::write_json(&state.launch_plan(), &request).unwrap();
    fs::write(state.log(), []).unwrap();
    fs::write(state.stop_marker(), []).unwrap();
    let registry = home.path().join("state/agentbox/gondolin-runs");
    fs::create_dir_all(&registry).unwrap();
    runs::write_json(&registry.join("run.json"), &task).unwrap();
    home
}

fn dashboard_page(home: &tempfile::TempDir) -> String {
    let response = dashboard_response(home);
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    response
}

fn dashboard_response(home: &tempfile::TempDir) -> String {
    let source = Source::Registry(home.path().join("state/agentbox/gondolin-runs"));
    let zone = TimeZone::get("Asia/Kolkata").unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_ip().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| serve(&server, &source, &zone));
        let response = request_page(address, "GET /", &address.to_string());
        server.unblock();
        let response = response.unwrap();
        assert!(response.contains("Content-Type: text/html; charset=utf-8\r\n"));
        response
    })
}

/// Send one request, returning socket errors or a read timeout.
fn request_page(address: std::net::SocketAddr, route: &str, host: &str) -> io::Result<String> {
    const RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(RESPONSE_TIMEOUT))?;
    write!(
        stream,
        "{route} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}
