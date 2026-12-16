//! Agent login, startup and retained run management.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use super::{VALID, check, failure, record_docker, run, setup};

#[test]
fn start_agent_invocation() {
    // The prompt is data on stdin, never part of the command line.
    let home = setup();
    let dir = home.path();
    record_docker(dir);
    for (agent, command) in [
        (
            "claude",
            "claude\n-p\n--output-format\nstream-json\n--verbose\n",
        ),
        ("codex", "codex\nexec\n--json\n-\n"),
    ] {
        fs::write(dir.join("run/run.toml"), VALID.replace("claude", agent)).unwrap();
        let output = run(&home, &["start", "run"]);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        let args = String::from_utf8(output.stdout).unwrap();
        let (options, script) = args.split_once("\n-ec\n").unwrap();
        assert!(options.starts_with("run\n--detach\n--init\n--pull=never\n--name\n"));
        let name = options.lines().nth(5).unwrap();
        assert!(options.contains(&format!("--label\nagentbox.job={name}\n")));
        assert!(!options.contains("dst=/agentbox,"));
        assert!(options.contains("dst=/workspace,volume-nocopy"));
        assert!(options.contains("--network=none\n--read-only"));
        assert!(!options.contains("--rm"));
        assert!(script.ends_with(&format!("\nagentbox\n{command}")));
        assert!(script.contains("\"$@\" < /PROMPT.md"));
        assert!(!args.contains("Run the tests."));
    }
}

#[test]
fn manage_run_states() {
    // Docker retains the run record even when the original manifest is gone.
    let home = setup();
    let dir = home.path();
    let docker = dir.join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
if [ "$1" = container ]; then
    read -r state code oom < status
    printf "run-id %s %s %s %s begin end\n" "$5" "$state" "$code" "${oom:-false}"
else
    echo "$@"
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    for (state, status) in [
        ("running 0", "running"),
        ("exited 0", "done"),
        ("exited 1", "failed"),
        ("exited 137", "interrupted"),
        ("exited 137 true", "out-of-memory"),
        ("exited 143", "interrupted"),
        ("exited 75", "incomplete"),
        ("exited 76", "limited"),
        ("exited 77", "login-required"),
    ] {
        fs::write(dir.join("status"), format!("{state}\n")).unwrap();
        let output = run(&home, &["status", "run"]);
        assert!(output.status.success(), "{output:?}");
        let line = if status == "running" {
            "running  started begin".to_string()
        } else {
            let code = state.split_whitespace().nth(1).unwrap();
            format!("{status} (exit {code})  started begin  finished end")
        };
        assert_eq!(
            output.stdout,
            format!("{line}\ncontainer run-id\n").as_bytes()
        );
        let resume = run(&home, &["resume", "run"]);
        if matches!(status, "running" | "done") {
            assert_eq!(
                failure(&resume),
                format!("cannot resume a run in state {status}\n")
            );
        } else {
            assert_eq!(resume.stdout, b"start run-id\n");
        }
    }
    for option in ["-f", "--follow"] {
        let output = run(&home, &["logs", option, "run"]);
        assert_eq!(output.stdout, b"logs --follow run-id\n");
    }
    for action in ["stop", "logs"] {
        let output = run(&home, &[action, "run"]);
        assert_eq!(output.stdout, format!("{action} run-id\n").as_bytes());
    }
}

#[test]
fn manage_unknown_container() {
    // Never stop an unrelated container, including one with the expected name.
    let home = setup();
    let docker = home.path().join("docker");
    let stop = || run(&home, &["stop", "run"]);
    assert!(failure(&stop()).contains("cannot inspect run"));
    record_docker(home.path());
    assert!(failure(&stop()).contains("docker inspect failed"));
    for response in ["invalid", "id other running 0 false begin end"] {
        fs::write(&docker, format!("#!/bin/sh\necho '{response}'\n")).unwrap();
        assert!(failure(&stop()).contains("unexpected Docker run metadata"));
    }
}

#[test]
fn start_completion_marker() {
    // Run the container's shell script locally with a harmless stand-in for the CLI.
    let home = setup();
    let dir = home.path();
    record_docker(dir);
    fs::write(dir.join("run/run.toml"), VALID).unwrap();
    let result = run(&home, &["start", "run"]);
    let args = String::from_utf8(result.stdout).unwrap();
    let (_, command) = args.split_once("\n-ec\n").unwrap();
    let (script, _) = command.split_once("\nagentbox\n").unwrap();
    let script = script
        .replace("/source/.", "run/project/.")
        .replace("/PROMPT.md", "../run/PROMPT.md");
    let turn = |body: &str| {
        Command::new("/bin/sh")
            .current_dir(dir)
            .env("HOME", dir.join("home"))
            .env("AGENTBOX_OUT", dir.join("out"))
            .args(["-ec", &script, "agentbox", "/bin/sh", "-c", body])
            .output()
            .unwrap()
    };
    let unfinished = turn("cat");
    assert_eq!(unfinished.stdout, b"Run the tests.");
    assert_eq!(unfinished.status.code(), Some(75));
    assert!(dir.join("home").is_dir());
    assert_eq!(turn("exit 23").status.code(), Some(1));
    assert!(turn("touch \"$AGENTBOX_OUT/DONE\"").status.success());
    assert!(turn("exit 23").status.success());
}

#[test]
fn login_hosted_run() {
    // Login shares only the selected agent's home with its background container.
    let home = setup();
    record_docker(home.path());
    let args = |action| {
        let output = run(&home, &[action, "run"]);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(check(&home, VALID).status.success());
    assert_eq!(
        failure(&run(&home, &["login", "run"])),
        "login requires hosted = true\n"
    );
    for (agent, command) in [("claude", "auth\nlogin"), ("codex", "login\n--device-auth")] {
        let manifest = format!(
            "hosted = true\n{}\nreferences.docs = 'project'",
            VALID.replace("claude", agent)
        );
        assert!(check(&home, &manifest).status.success());
        let login = args("login");
        assert!(login.ends_with(&format!("--entrypoint={agent}\nalpine:3.23\n{command}\n")));
        assert!(login.contains("--log-driver=none"));
        assert!(!login.contains("type=bind"));
        assert_eq!(login.matches("type=volume").count(), 1);
        let volume = login
            .lines()
            .find(|s| s.starts_with("type=volume"))
            .unwrap();
        assert!(volume.ends_with(&format!("-{agent}-home,dst=/agent-home,volume-nocopy")));
        let start = args("start");
        assert!(start.contains(volume));
        for command in [login, start] {
            assert!(command.contains("--network=bridge\n--env=HOME=/agent-home"));
            assert!(!command.contains("--network=none"));
        }
        let shell = run(&home, &["shell", "--persist", "run"]);
        let shell = String::from_utf8(shell.stdout).unwrap();
        assert!(shell.contains("--network=none"));
        assert!(!shell.contains("/agent-home"));
    }
}

#[test]
fn start_recovery() {
    // Supervision is opt-in and its bounds must be nonzero.
    let home = setup();
    record_docker(home.path());
    for (attempts, timeout) in [(0, 5), (1, 0)] {
        let manifest =
            format!("{VALID}\n[recovery]\nattempts = {attempts}\ntimeout_seconds = {timeout}");
        assert!(failure(&check(&home, &manifest)).contains("invalid run/run.toml"));
    }
    for (setting, mode) in [("", "fresh"), ("resume_session = true", "resume")] {
        let manifest = format!("{VALID}\n[recovery]\nattempts = 1\ntimeout_seconds = 5\n{setting}");
        assert!(check(&home, &manifest).status.success());
        let output = run(&home, &["start", "run"]);
        let args = String::from_utf8(output.stdout).unwrap();
        assert!(args.contains(",dst=/agentbox,readonly,bind-recursive=disabled"));
        assert!(args.contains("exec /agentbox __run \"$@\""));
        assert!(args.contains(&format!("\n1\n5\n{mode}\n/PROMPT.md\nclaude\n")));
    }
}

#[test]
fn start_output_directory() {
    // Only persistent modes share output. Legacy runs keep their volume contents.
    let home = setup();
    let dir = home.path().canonicalize().unwrap().join("run");
    record_docker(home.path());
    assert!(check(&home, VALID).status.success());
    let out = dir.join("out");
    assert!(!out.exists());
    let args = |args: &[&str]| {
        let result = run(&home, args);
        assert_eq!(result.status.code(), Some(17), "{result:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    let mount = format!(
        "type=bind,src={},dst=/workspace/out,bind-recursive=disabled\n",
        out.display()
    );
    assert!(args(&["start", "run"]).contains(&mount));
    fs::write(out.join("DONE"), "").unwrap();
    assert!(args(&["shell", "--persist", "run"]).contains(&mount));
    assert!(out.join("DONE").is_file());
    fs::rename(dir.join("run.toml"), dir.join("job.toml")).unwrap();
    assert!(!args(&["start", "run"]).contains("dst=/workspace/out"));
}

#[test]
fn check_unsafe_output() {
    // A writable mount must never redirect into the project or a reference.
    let home = setup();
    let dir = home.path().join("run");
    let out = dir.join("out");
    let rejected = |manifest: &str| {
        assert_eq!(
            failure(&check(&home, manifest)),
            "out must be a separate directory outside the project and references\n"
        );
    };
    rejected(&VALID.replace("project", "."));
    std::os::unix::fs::symlink("project", &out).unwrap();
    rejected(VALID);
    fs::remove_file(&out).unwrap();
    fs::write(&out, "").unwrap();
    rejected(VALID);
    fs::remove_file(&out).unwrap();
    fs::create_dir(&out).unwrap();
    rejected(&format!("{VALID}\nreferences.docs = 'out'"));
}
