//! Dashboard snapshots from retained Docker jobs.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::{failure, job, run};

#[test]
fn dash_retained_jobs() {
    // Only owned jobs belong in the snapshot. State and title can both contain pipes.
    let home = job();
    let docker = home.path().join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
case "$1" in
    ps)
        case "$5" in
            label=agentbox.job=agentbox-*) exit 0 ;;
            label=agentbox.job) ;;
            *) exit 1 ;;
        esac
        echo 'one agentbox-job agentbox-job'
        echo 'two agentbox-old agentbox-old'
        echo 'three agentbox-gone agentbox-gone'
        echo 'four wrong wrong'
        echo 'five agentbox-mismatch different'
        ;;
    container)
        case "$5" in
            one) echo '{"Status":"exited","ExitCode":0,"Error":"a|b"}|claude|<project>|Refreshes every 15 seconds' ;;
            two) echo '{"Status":"running"}|codex|' ;;
            three) echo '{"Status":"running"}|agent|gone'; exit 1 ;;
            *) echo '{"Status":"running"}|agent|unexpected' ;;
        esac ;;
    logs)
        [ "$2" = one ] || exit 1
        echo 'garbled'
        echo '{"type":"result","usage":{"input_tokens":42}}' ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let output = run(&home, &["dash", "--once"]);
    assert!(output.status.success(), "{output:?}");
    let html = String::from_utf8(output.stdout).unwrap();
    assert!(html.contains("Retained logs · Snapshot"));
    assert!(!html.contains("http-equiv"));
    assert_eq!(html.matches("<article>").count(), 2);
    assert!(html.contains("&lt;project&gt;|Refreshes every 15 seconds</h2><b>done</b>"));
    assert!(html.contains("<td>42</td>"));
    assert!(html.contains("agentbox-old"));
    assert!(html.contains("logs unavailable"));
    let empty = run(&home, &["dash", "--once", "job"]);
    assert!(
        String::from_utf8(empty.stdout)
            .unwrap()
            .contains("No retained jobs")
    );
    fs::write(docker, "#!/bin/sh\nexit 1\n").unwrap();
    assert!(failure(&run(&home, &["dash", "--once"])).contains("cannot list Docker jobs"));
}

#[test]
fn dash_missing_job() {
    // Resolve a job filter before invoking Docker, preserving the failed path.
    let home = job();
    let output = run(&home, &["dash", "--once", "missing"]);
    let error = fs::canonicalize(home.path().join("missing")).unwrap_err();
    assert_eq!(
        failure(&output),
        format!("error: cannot resolve missing: {error}\n")
    );
}
