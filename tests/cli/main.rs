//! Exercise run commands from outside the task directory.

use std::fs;
use std::process::{Command, Output};
use tempfile::TempDir;

mod dashboard;
mod exec;
mod health;
mod runs;
mod workspace;

/// A minimal manifest for the project directory created by `setup`.
const VALID: &str = "agent = 'claude'\n[workspace]\npath = 'project'";

#[test]
fn usage_invalid_arguments() {
    // Missing, extra and unknown arguments are CLI errors.
    let home = tempfile::tempdir().unwrap();
    for (args, reason) in [
        (&["check"][..], "required arguments were not provided"),
        (&["check", "run", "extra"], "unexpected argument 'extra'"),
        (&["other", "run"], "unrecognized subcommand 'other'"),
        (&["dashboard", "--bad"], "unexpected argument '--bad'"),
        (&["dashboard", "--once"], "unexpected argument '--once'"),
        (
            &["dashboard", "--bad", "run"],
            "unexpected argument '--bad'",
        ),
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
        (&["shell", "run"], "unrecognized subcommand 'shell'"),
    ] {
        let output = run_agentbox(&home, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(output.stdout, b"");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.starts_with("error: "), "{error}");
        assert!(error.contains(reason), "{error}");
        let command = if matches!(args[0], "other" | "status" | "shell") {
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
    // Help must work without a run or VM and omit the internal supervisor.
    let home = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (&["--help"][..], "agentbox <COMMAND>"),
        (&["--help"], "Sign in to the agent subscription"),
        (&["--help"], "Start work in a background sandbox"),
        (&["--help"], "Stop the background sandbox for this task"),
        (
            &["--help"],
            "Restart the sandbox to continue unfinished work",
        ),
        (&["help"], "agentbox <COMMAND>"),
        (&["check", "--help"], "<TASK_DIR>"),
        (&["dashboard", "--help"], "[TASK_DIR]"),
        (
            &["dashboard", "--help"],
            "Omit it to show all existing Agentbox sandboxes",
        ),
        (&["health", "--help"], "--json"),
        (
            &["--help"],
            "Show captured output from the Agentbox sandbox",
        ),
        (&["logs", "-h"], "-f, --follow"),
    ] {
        let output = run_agentbox(&home, args);
        assert!(output.status.success(), "{output:?}");
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(help.contains(expected), "{help}");
        assert!(!help.contains("__supervise"));
    }
}

#[test]
fn version_package_metadata() {
    // Both flags report the Cargo package version without requiring a run.
    let home = tempfile::tempdir().unwrap();
    for flag in ["-V", "--version"] {
        let output = run_agentbox(&home, &[flag]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            output.stdout,
            concat!("agentbox ", env!("CARGO_PKG_VERSION"), "\n").as_bytes(),
            "{flag}"
        );
        assert_eq!(output.stderr, b"", "{flag}");
    }
}

#[test]
fn check_from_outside_task_directory() {
    let home = setup();
    fs::write(home.path().join("sdk.mjs"), "").unwrap();
    fs::create_dir(home.path().join("image")).unwrap();
    let output = check_manifest(
        &home,
        "agent = 'codex'\nworkspace.path = '~/run/project'\n[gondolin]\nsdk = '../sdk.mjs'\nimage = '../image'",
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"run configuration is valid\n");
    assert_eq!(output.stderr, b"");

    let output = check_manifest(&home, "agent = 'claude'\nworkspace.path = ''");
    assert_eq!(
        assert_command_failure(&output),
        "workspace.path must not be empty\n"
    );
}

#[test]
fn check_requires_gondolin_settings() {
    let home = setup();
    assert_eq!(
        assert_command_failure(&check_manifest(&home, VALID)),
        "cannot manage Gondolin run: set [gondolin] sdk and image in run.toml\n"
    );
}

#[test]
fn check_rejects_incorrect_runtime_asset_types() {
    let home = setup();
    let file = home.path().join("sdk.mjs");
    let image = home.path().join("image");
    fs::write(&file, "").unwrap();
    fs::create_dir(&image).unwrap();
    for (kind, path, assets) in [
        ("SDK", &image, "sdk = '../image'\nimage = '../image'"),
        ("image", &file, "sdk = '../sdk.mjs'\nimage = '../sdk.mjs'"),
    ] {
        let manifest = format!("{VALID}\n[gondolin]\n{assets}");
        let output = check_manifest(&home, &manifest);
        assert_eq!(
            assert_command_failure(&output),
            format!(
                "Gondolin {kind} has the wrong file type: {}\n",
                path.display()
            )
        );
    }
}

/// Create task inputs and leave manifest and VM setup to each test.
fn setup() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("run");
    fs::create_dir_all(dir.join("project")).unwrap();
    fs::write(dir.join("PROMPT.md"), "Run the tests.").unwrap();
    home
}

fn check_manifest(home: &TempDir, manifest: &str) -> Output {
    fs::write(home.path().join("run/run.toml"), manifest).unwrap();
    run_agentbox(home, &["check", "run"])
}

/// Run from outside the task with a private home and no host tools on PATH.
fn run_agentbox(home: &TempDir, args: &[&str]) -> Output {
    agentbox_command(home, args).output().unwrap()
}

/// Build a CLI invocation with the test directory as its home and PATH.
fn agentbox_command(home: &TempDir, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agentbox"));
    command
        .env_remove("RUST_LOG")
        .env("XDG_STATE_HOME", home.path().join("state"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("PATH", home.path())
        .args(args);
    command
}

/// Assert the CLI's runtime error contract and return the logged message.
fn assert_command_failure(output: &Output) -> &str {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"");
    std::str::from_utf8(&output.stderr)
        .unwrap()
        .strip_prefix("ERROR [agentbox] ")
        .expect("runtime errors must be logged to stderr")
}
