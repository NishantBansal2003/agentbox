//! Live dashboards backed by fake Docker runs.

use super::{agentbox_command, assert_command_failure, run_agentbox, setup};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const ADDRESS: &str = "127.0.0.1:8765";

/// Own the dashboard process so it releases its listener if a test panics.
struct DashboardServer(Child);

#[test]
fn dashboard_missing_run() {
    // Resolve a run filter before invoking Docker, preserving the failed path.
    let home = setup();
    let output = run_agentbox(&home, &["dashboard", "missing"]);
    let error = fs::canonicalize(home.path().join("missing")).unwrap_err();
    assert_eq!(
        assert_command_failure(&output),
        format!("cannot resolve missing: {error}\n")
    );
}

#[test]
fn dashboard_retained_runs() {
    // Use one listener at a time because the CLI uses a fixed port.
    let home = setup();
    let mut server = DashboardServer::start(&home, &["dashboard"]);
    assert!(
        server
            .fetch_dashboard_body()
            .starts_with("cannot list Docker runs: ")
    );

    let docker = home.path().join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
case "$1" in
    ps)
        case "$5" in
            label=agentbox.run=agentbox-*) exit 0 ;;
            label=agentbox.run) ;;
            *) exit 1 ;;
        esac
        echo 'one agentbox-run agentbox-run'
        echo 'two agentbox-old agentbox-old'
        echo 'three agentbox-gone agentbox-gone'
        echo 'four wrong wrong'
        echo 'five agentbox-mismatch different'
        echo 'six agentbox-extra agentbox-extra unexpected'
        ;;
    container)
        case "$5" in
            one) echo '{"id":"one","owner":"agentbox-run","agent":"claude","title":"<project>|Refreshes every 15 seconds","state":{"Status":"exited","ExitCode":0,"StartedAt":"begin","FinishedAt":"end","Error":"a|b"}}' ;;
            two) echo '{"id":"two","owner":"agentbox-old","agent":"codex","title":"","state":{"Status":"running"}}' ;;
            three) echo '{"Status":"running"}|agent|gone'; exit 1 ;;
            *) echo '{"Status":"running"}|agent|unexpected' ;;
        esac ;;
    logs)
        [ "$2" = one ] || exit 1
        echo '{"type":"result","usage":{"input_tokens":12}}'
        echo 'garbled'
        echo '{"type":"result","usage":{"input_tokens":30}}'
        printf '%s' '{"agentbox":"turn_timeout"}' ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let html = server.fetch_dashboard_body();
    assert!(html.contains("Retained logs · Refreshes every 15 seconds"));
    assert!(html.contains(r#"<meta http-equiv="refresh" content="15">"#));
    assert_eq!(html.matches("<article>").count(), 2);
    assert!(html.contains("&lt;project&gt;|Refreshes every 15 seconds</h2><b>done</b>"));
    assert!(html.contains("Container <code>one</code>"));
    assert!(html.contains("Started begin"));
    assert!(html.contains("Finished end"));
    assert!(html.contains("Exit code 0"));
    assert!(html.contains("Docker error a|b"));
    assert!(html.contains("Last reported issue: The agent turn exceeded its wall-clock limit"));
    assert!(html.contains("<td>42</td>"));
    assert!(html.contains("agentbox-old"));
    assert!(html.contains("logs unavailable"));
    drop(server);

    let mut server = DashboardServer::start(&home, &["dashboard", "run"]);
    assert!(server.fetch_dashboard_body().contains("No retained runs"));
    fs::write(docker, "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(server.fetch_dashboard_body(), "cannot list Docker runs");
}

impl DashboardServer {
    /// Bound startup and HTTP I/O for the local fixture.
    const TIMEOUT: Duration = Duration::from_secs(5);

    fn start(home: &TempDir, args: &[&str]) -> Self {
        // Wait for this child to report binding before sending any requests.
        const POLL: Duration = Duration::from_millis(10);
        let path = home.path().join("dashboard.log");
        let mut server = Self(
            agentbox_command(home, args)
                .stdout(Stdio::null())
                .stderr(fs::File::create(&path).unwrap())
                .spawn()
                .unwrap(),
        );
        let startup_started_at = Instant::now();
        let ready = format!("Agentbox dashboard at http://{ADDRESS}/");
        loop {
            let log = fs::read_to_string(&path).unwrap();
            if log.contains(&ready) {
                return server;
            }
            assert!(
                server.0.try_wait().unwrap().is_none()
                    && startup_started_at.elapsed() < Self::TIMEOUT,
                "dashboard failed to start: {log}"
            );
            thread::sleep(POLL);
        }
    }

    fn fetch_dashboard_body(&mut self) -> String {
        assert!(
            self.0.try_wait().unwrap().is_none(),
            "dashboard exited before the request"
        );
        let mut socket = TcpStream::connect_timeout(&ADDRESS.parse().unwrap(), Self::TIMEOUT)
            .expect("connect to the dashboard");
        socket.set_read_timeout(Some(Self::TIMEOUT)).unwrap();
        socket.set_write_timeout(Some(Self::TIMEOUT)).unwrap();
        write!(socket, "GET / HTTP/1.0\r\nHost: {ADDRESS}\r\n\r\n").unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(
            headers.lines().next().unwrap().contains(" 200 "),
            "{response}"
        );
        body.to_owned()
    }
}

impl Drop for DashboardServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
