//! Exercise run commands from outside the task directory.

use common::{Sandbox, assert_command_failure};
use std::fs;
use std::process::Output;

mod clean;
#[path = "../common/mod.rs"]
mod common;
mod dashboard;
mod exec;
mod health;
mod recovery;
mod runs;
mod workspace;

/// A minimal manifest for the project directory created by `Sandbox::new`.
const VALID: &str = "agent = 'claude'\n[workspace]\npath = 'project'";

#[test]
fn usage_invalid_arguments() {
    // Missing, extra and unknown arguments are CLI errors.
    let home = Sandbox::new();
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
        (&["logs", "-ff", "run"], "cannot be used multiple times"),
        (
            &["login", "--vm-sdk", "sdk", "run"],
            "--vm-image <VM_IMAGE>",
        ),
        (
            &["login", "--vm-image", "image", "run"],
            "--vm-sdk <VM_SDK>",
        ),
        (
            &["exec", "--sdk", "sdk", "--image", "img", "run", "arg"],
            "unexpected argument 'arg'",
        ),
        (
            &["exec", "--sdk", "sdk", "--image", "img", "run", "--"],
            "required arguments were not provided",
        ),
        (
            &["health", "--json", "--json", "run"],
            "cannot be used multiple times",
        ),
        (&["status", "run"], "unrecognized subcommand 'status'"),
        (&["check", "--copy", "run"], "unexpected argument '--copy'"),
        (&["shell", "run"], "unrecognized subcommand 'shell'"),
    ] {
        let output = home.run(args);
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
fn usage_missing_command() {
    let home = Sandbox::new();
    let output = home.run(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"");
    assert_eq!(output.stderr, home.run(&["-h"]).stdout);
}

#[test]
fn exec_non_utf8_guest_command() {
    use std::os::unix::ffi::OsStrExt;
    let output = Sandbox::new()
        .command(&["exec", "--sdk", "sdk", "--image", "image", "run", "--"])
        .arg(std::ffi::OsStr::from_bytes(b"\xff"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"");
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("invalid UTF-8")
    );
}

#[test]
fn help_public_commands() {
    // Help must work without a run or VM and omit the internal supervisor.
    let home = Sandbox::new();
    for (args, expected) in [
        (&["--help"][..], "agentbox <COMMAND>"),
        (&["--help"], "Sign in to the agent subscription"),
        (&["--help"], "Start work in a background sandbox"),
        (&["--help"], "Stop the background sandbox for this task"),
        (
            &["--help"],
            "Restart the sandbox to continue unfinished work",
        ),
        (&["clean", "--help"], "-y, --yes"),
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
        let output = home.run(args);
        assert!(output.status.success(), "{output:?}");
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(help.contains(expected), "{help}");
        assert!(!help.contains("__guest-logout"));
        assert!(!help.contains("__supervise"));
        assert!(!help.contains("__vm-worker"), "{args:?}");
        assert!(!help.contains("__check-claude-auth"), "{args:?}");
    }
}

#[test]
fn help_command_usage() {
    let home = Sandbox::new();
    for (name, usage) in [
        ("check", "<TASK_DIR>"),
        ("clean", "[OPTIONS] <TASK_DIR>"),
        (
            "exec",
            "[OPTIONS] --sdk <SDK> --image <IMAGE> <TASK_DIR> -- <COMMAND>...",
        ),
        ("login", "[OPTIONS] <TASK_DIR>"),
        ("start", "<TASK_DIR>"),
        ("stop", "<TASK_DIR>"),
        ("resume", "<TASK_DIR>"),
        ("health", "[OPTIONS] <TASK_DIR>"),
        ("logs", "[OPTIONS] <TASK_DIR>"),
        ("dashboard", "[TASK_DIR]"),
        ("__vm-worker", "<STATE>"),
    ] {
        let output = home.run(&[name, "--help"]);
        assert_eq!(output.status.code(), Some(0), "{name}");
        assert_eq!(output.stderr, b"", "{name}");
        assert_eq!(output.stdout, home.run(&["help", name]).stdout, "{name}");
        let help = String::from_utf8(output.stdout).unwrap();
        let line = help
            .lines()
            .find(|line| line.starts_with("Usage:"))
            .unwrap();
        assert_eq!(line, format!("Usage: agentbox {name} {usage}"), "{name}");
    }
}

#[test]
fn version_package_metadata() {
    // Both flags report the Cargo package version without requiring a run.
    let home = Sandbox::new();
    for flag in ["-V", "--version"] {
        let output = home.run(&[flag]);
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
    let home = Sandbox::new();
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
fn check_validates_without_applying_vm_limits() {
    let home = Sandbox::new();
    fs::write(home.path().join("sdk.mjs"), "").unwrap();
    fs::create_dir(home.path().join("image")).unwrap();
    let output = check_manifest(
        &home,
        "agent = 'claude'\nlimits.pids = 1\ndevices.kvm = true\n[gondolin]\nsdk = '~/sdk.mjs'\nimage = '~/image'",
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"run configuration is valid\n");
    assert_eq!(output.stderr, b"");
    for path in ["state", "run/out", "run/.agentbox-gondolin"] {
        assert!(!home.path().join(path).exists(), "{path}");
    }
}

#[test]
fn check_logging_filter() {
    let home = Sandbox::new();
    fs::write(home.path().join("run/run.toml"), VALID).unwrap();
    for (level, expected) in [
        ("off", ""),
        (
            "info",
            "ERROR [agentbox] cannot manage Gondolin run: set [gondolin] sdk and image in run.toml\n",
        ),
    ] {
        let output = home
            .command(&["check", "run"])
            .env("RUST_LOG", level)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{level}");
        assert_eq!(output.stdout, b"", "{level}");
        assert_eq!(output.stderr, expected.as_bytes(), "{level}");
    }
}

#[test]
fn check_requires_gondolin_settings() {
    let home = Sandbox::new();
    assert_eq!(
        assert_command_failure(&check_manifest(&home, VALID)),
        "cannot manage Gondolin run: set [gondolin] sdk and image in run.toml\n"
    );
}

#[test]
fn check_rejects_incorrect_runtime_asset_types() {
    let home = Sandbox::new();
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

fn check_manifest(home: &Sandbox, manifest: &str) -> Output {
    fs::write(home.path().join("run/run.toml"), manifest).unwrap();
    home.run(&["check", "run"])
}
