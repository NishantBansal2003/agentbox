//! Exercise job commands from outside the job directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

use tempfile::TempDir;

mod config;
mod dashboard;
mod jobs;
mod shell;

const VALID: &str = "agent = 'claude'\n[workspace]\npath = 'project'";

fn run(home: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agentbox"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("PATH", home.path())
        .args(args)
        .output()
        .unwrap()
}

fn job() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("job");
    fs::create_dir_all(dir.join("project")).unwrap();
    fs::write(dir.join("PROMPT.md"), "Run the tests.").unwrap();
    home
}

fn check(home: &TempDir, manifest: &str) -> Output {
    fs::write(home.path().join("job/job.toml"), manifest).unwrap();
    run(home, &["check", "job"])
}

fn failure(output: &Output) -> &str {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"");
    std::str::from_utf8(&output.stderr).unwrap()
}

fn record_docker(dir: &std::path::Path) {
    let docker = dir.join("docker");
    fs::write(&docker, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 17\n").unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn usage_invalid_arguments() {
    // Missing, extra and unknown arguments are CLI errors.
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["check"][..],
        &["check", "job", "extra"],
        &["other", "job"],
        &["dash", "--bad"],
        &["dash", "--bad", "job"],
        &["logs", "--invalid", "job"],
        &["status", "-f", "job"],
        &["check", "--copy", "job"],
        &["shell", "--copy"],
        &["shell", "--persist"],
        &["shell", "--copy", "--persist", "job"],
        &["check", "--persist", "job"],
        &["shell", "--unknown", "job"],
    ] {
        let output = run(&home, args);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(
            output.stderr,
            b"usage: agentbox <check|login|start|stop|resume|status> <job-directory>\n       agentbox dash [--once] [job-directory]\n       agentbox logs [-f|--follow] <job-directory>\n       agentbox shell [--copy|--persist] <job-directory>\n"
        );
    }
}

#[test]
fn help_public_commands() {
    // Help must work without a job or Docker and omit the internal supervisor.
    let home = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (&["--help"][..], "agentbox <COMMAND>"),
        (&["logs", "-h"], "-f, --follow"),
        (&["shell", "--help"], "--persist"),
    ] {
        let output = run(&home, args);
        assert!(output.status.success(), "{output:?}");
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(help.contains(expected), "{help}");
        assert!(!help.contains("__run"));
    }
}
