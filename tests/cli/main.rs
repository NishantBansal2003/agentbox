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
        .env_remove("RUST_LOG")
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
    std::str::from_utf8(&output.stderr)
        .unwrap()
        .strip_prefix("ERROR [agentbox::commands] ")
        .expect("runtime errors must be logged to stderr")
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
    for (args, reason) in [
        (&["check"][..], "required arguments were not provided"),
        (&["check", "job", "extra"], "unexpected argument 'extra'"),
        (&["other", "job"], "unrecognized subcommand 'other'"),
        (&["dash", "--bad"], "unexpected argument '--bad'"),
        (&["dash", "--bad", "job"], "unexpected argument '--bad'"),
        (
            &["logs", "--invalid", "job"],
            "unexpected argument '--invalid'",
        ),
        (
            &["logs", "--folow", "job"],
            "a similar argument exists: '--follow'",
        ),
        (&["status", "-f", "job"], "unexpected argument '-f'"),
        (&["check", "--copy", "job"], "unexpected argument '--copy'"),
        (&["shell", "--copy"], "required arguments were not provided"),
        (
            &["shell", "--persist"],
            "required arguments were not provided",
        ),
        (
            &["shell", "--copy", "--persist", "job"],
            "'--copy' cannot be used with '--persist'",
        ),
        (
            &["check", "--persist", "job"],
            "unexpected argument '--persist'",
        ),
        (
            &["shell", "--unknown", "job"],
            "unexpected argument '--unknown'",
        ),
    ] {
        let output = run(&home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(output.stdout, b"");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.starts_with("error: "), "{error}");
        assert!(error.contains(reason), "{error}");
        let command = if args[0] == "other" {
            "<COMMAND>"
        } else {
            args[0]
        };
        assert!(
            error.contains(&format!("Usage: agentbox {command}")),
            "{error}"
        );
        assert!(error.contains("try '--help'"), "{error}");
    }
}

#[test]
fn help_public_commands() {
    // Help must work without a job or Docker and omit the internal supervisor.
    let home = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (&["--help"][..], "agentbox <COMMAND>"),
        (&["help"], "agentbox <COMMAND>"),
        (&["help", "shell"], "--persist"),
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

#[test]
fn version_package_metadata() {
    // Both flags report the Cargo package version without requiring a job.
    let home = tempfile::tempdir().unwrap();
    for flag in ["-V", "--version"] {
        let output = run(&home, &[flag]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            output.stdout,
            concat!("agentbox ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
        );
        assert_eq!(output.stderr, b"");
    }
}
