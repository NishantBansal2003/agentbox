//! Exercise run commands from outside the run directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};
use tempfile::TempDir;

mod dashboard;
mod health;
mod runs;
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

fn setup() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("run");
    fs::create_dir_all(dir.join("project")).unwrap();
    fs::write(dir.join("PROMPT.md"), "Run the tests.").unwrap();
    home
}

fn check(home: &TempDir, manifest: &str) -> Output {
    fs::write(home.path().join("run/run.toml"), manifest).unwrap();
    run(home, &["check", "run"])
}

fn failure(output: &Output) -> &str {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"");
    std::str::from_utf8(&output.stderr)
        .unwrap()
        .strip_prefix("ERROR [agentbox] ")
        .expect("runtime errors must be logged to stderr")
}

fn record_docker(dir: &std::path::Path) {
    let docker = dir.join("docker");
    fs::write(&docker, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 17\n").unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn check_from_outside_run_directory() {
    // The CLI uses the supplied run directory and the caller's home.
    let home = setup();
    let output = check(&home, "agent = 'codex'\nworkspace.path = '~/run/project'");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"run configuration is valid\n");
    assert_eq!(output.stderr, b"");

    let output = check(&home, "agent = 'claude'\nworkspace.path = ''");
    assert_eq!(failure(&output), "workspace.path must not be empty\n");
}

#[test]
fn usage_invalid_arguments() {
    // Missing, extra and unknown arguments are CLI errors.
    let home = tempfile::tempdir().unwrap();
    for (args, reason) in [
        (&["check"][..], "required arguments were not provided"),
        (&["check", "run", "extra"], "unexpected argument 'extra'"),
        (&["other", "run"], "unrecognized subcommand 'other'"),
        (&["dash", "--bad"], "unexpected argument '--bad'"),
        (&["dash", "--bad", "run"], "unexpected argument '--bad'"),
        (
            &["logs", "--invalid", "run"],
            "unexpected argument '--invalid'",
        ),
        (
            &["logs", "--folow", "run"],
            "a similar argument exists: '--follow'",
        ),
        (&["status", "run"], "unrecognized subcommand 'status'"),
        (&["check", "--copy", "run"], "unexpected argument '--copy'"),
        (&["shell", "--copy"], "required arguments were not provided"),
        (
            &["shell", "--persist"],
            "required arguments were not provided",
        ),
        (
            &["shell", "--copy", "--persist", "run"],
            "'--copy' cannot be used with '--persist'",
        ),
        (
            &["check", "--persist", "run"],
            "unexpected argument '--persist'",
        ),
        (
            &["shell", "--unknown", "run"],
            "unexpected argument '--unknown'",
        ),
    ] {
        let output = run(&home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(output.stdout, b"");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.starts_with("error: "), "{error}");
        assert!(error.contains(reason), "{error}");
        let command = if matches!(args[0], "other" | "status") {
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
    // Help must work without a run or Docker and omit the internal supervisor.
    let home = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (&["--help"][..], "agentbox <COMMAND>"),
        (&["--help"], "Sign in to the agent provider"),
        (&["--help"], "Start work in a background sandbox"),
        (&["--help"], "Stop the background sandbox for this task"),
        (
            &["--help"],
            "Restart the sandbox to continue unfinished work",
        ),
        (&["help"], "agentbox <COMMAND>"),
        (&["help", "shell"], "--persist"),
        (&["check", "--help"], "<RUN_DIR>"),
        (&["dash", "--help"], "[RUN_DIR]"),
        (&["health", "--help"], "--json"),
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
    // Both flags report the Cargo package version without requiring a run.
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
