//! Dashboard snapshots from retained Docker runs.

use super::{failure, run, setup};
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
fn dashboard_retained_runs() {
    // Only owned runs belong in the snapshot. State and title can both contain
    // pipes.
    let home = setup();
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
    let output = run(&home, &["dashboard", "--once"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let html = String::from_utf8(output.stdout).unwrap();
    assert!(html.contains("Retained logs · Snapshot"));
    assert!(!html.contains("http-equiv"));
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
    let empty = run(&home, &["dashboard", "--once", "run"]);
    assert!(
        String::from_utf8(empty.stdout)
            .unwrap()
            .contains("No retained runs")
    );
    fs::write(docker, "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(
        failure(&run(&home, &["dashboard", "--once"])),
        "cannot list Docker runs\n"
    );
}

#[test]
fn dashboard_missing_run() {
    // Resolve a run filter before invoking Docker, preserving the failed path.
    let home = setup();
    let output = run(&home, &["dashboard", "--once", "missing"]);
    let error = fs::canonicalize(home.path().join("missing")).unwrap_err();
    assert_eq!(
        failure(&output),
        format!("cannot resolve missing: {error}\n")
    );
}

#[test]
fn dashboard_docker_missing() {
    // A snapshot reports which Docker operation failed when Docker is
    // unavailable.
    let home = setup();
    let output = run(&home, &["dashboard", "--once"]);
    let error = std::process::Command::new(home.path().join("docker"))
        .output()
        .expect_err("the test directory must not contain Docker");
    assert_eq!(
        failure(&output),
        format!("cannot list Docker runs: {error}\n")
    );
}
