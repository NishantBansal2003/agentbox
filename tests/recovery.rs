//! Exercise the container entry point without Docker or provider credentials.

use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn supervise_invalid_arguments() {
    // Reject malformed settings before opening files or launching an agent.
    let root = tempfile::tempdir().unwrap();
    let invalid: &[&[&str]] = &[
        &[][..],
        &["1", "5", "fresh", "prompt"],
        &["0", "5", "fresh", "prompt", "claude"],
        &["1", "0", "fresh", "prompt", "claude"],
        &["1", "5", "bad", "prompt", "claude"],
        &["1", "5", "Resume", "prompt", "claude"],
        &["1", "5", "fresh", "prompt", "other"],
        &["1", "5", "fresh", "prompt", "CLAUDE"],
    ];
    let mut malformed = ["1", "5", "fresh", "prompt", "claude"]
        .map(OsStr::new)
        .to_vec();
    malformed.push(OsStr::from_bytes(b"\xff"));
    let invalid = invalid
        .iter()
        .map(|args| args.iter().map(OsStr::new).collect::<Vec<_>>())
        .chain([malformed]);
    for args in invalid {
        let output = Command::new(env!("CARGO_BIN_EXE_agentbox"))
            .env_remove("RUST_LOG")
            .current_dir(root.path())
            .env("AGENTBOX_OUT", root.path().join("out"))
            .env("HOME", root.path().join("home"))
            .arg("__supervise")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            output.stderr,
            b"ERROR [agentbox] invalid recovery arguments\n"
        );
        assert!(!root.path().join("home").exists());
        assert!(!root.path().join("out").exists());
    }
}

#[test]
fn supervise_applies_optional_model_and_effort() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::write(dir.join("prompt"), "test\n").unwrap();
    for (agent, flags, effort_arg) in [
        ("claude", &["-p"][..], "--effort=high"),
        (
            "codex",
            &["exec", "--json", "-"][..],
            "-c model_reasoning_effort=high",
        ),
    ] {
        let executable = dir.join(agent);
        fs::write(
            &executable,
            r#"#!/bin/sh
for arg do
    case "$arg" in
        --model=*|--effort=*) printf '%s\n' "$arg" >&2;;
        model_reasoning_effort=*) printf '%s %s\n' "$previous" "$arg" >&2;;
    esac
    previous=$arg
done
"#,
        )
        .unwrap();
        fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
        let state = json!({"session": "b0043530-ee60-4cd2-9d06-871d2be1b637"}).to_string();
        fs::write(dir.join(format!(".{agent}-state.json")), state).unwrap();
        for (mode, model, effort) in [
            ("fresh", "fixture-model", "high"),
            ("resume", "fixture-model", "high"),
            ("fresh", "fixture-model", ""),
            ("fresh", "", "high"),
            ("fresh", "", ""),
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_agentbox"))
                .env_remove("RUST_LOG")
                .current_dir(dir)
                .env("HOME", dir)
                .env("PATH", dir)
                .env("AGENTBOX_OUT", dir.join("out"))
                .env("AGENTBOX_MODEL", model)
                .env("AGENTBOX_EFFORT", effort)
                .args(["__supervise", "1", "5", mode, "prompt", agent])
                .args(flags)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(75), "{agent} {mode}: {output:?}");
            let mut expected = String::new();
            if !model.is_empty() {
                expected.push_str("--model=fixture-model\n");
            }
            if !effort.is_empty() {
                expected.push_str(effort_arg);
                expected.push('\n');
            }
            assert_eq!(output.stderr, expected.as_bytes(), "{agent} {mode}");
        }
    }
}

#[test]
fn supervise_recovers_session_from_checkpoint() {
    // Reuse a saved session, but start fresh after interrupted checkpoint
    // writes.
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let claude = dir.join("claude");
    fs::write(
        &claude,
        r#"#!/bin/sh
set -e
read -r task
test "$task" = 'literal $HOME'
while [ "$#" -gt 0 ] && [ "$1" != --resume ]; do shift; done
printf '%s\n' "$*" >&2
echo '{broken'
: > "$AGENTBOX_OUT/DONE"
"#,
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.join("prompt"), "literal $HOME\n").unwrap();
    let session = "b0043530-ee60-4cd2-9d06-871d2be1b637";
    let saved = json!({"session": session, "reset": 1}).to_string();
    for (state, args) in [
        (saved.as_str(), format!("--resume {session}")),
        ("[]", String::new()),
        ("{\"session\":", String::new()),
        (r#"{"session":"--help"}"#, String::new()),
    ] {
        fs::write(dir.join(".claude-state.json"), state).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_agentbox"))
            .env_remove("RUST_LOG")
            .env_remove("AGENTBOX_MODEL")
            .env_remove("AGENTBOX_EFFORT")
            .current_dir(dir)
            .env("HOME", dir.join("home"))
            .env("PATH", dir)
            .env("AGENTBOX_OUT", dir.join("out"))
            .args(["__supervise", "1", "5", "resume", "prompt", "claude", "-p"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stderr, format!("{args}\n").as_bytes());
        assert!(dir.join("home").is_dir());
        fs::remove_file(dir.join("out/DONE")).unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<_> = stdout.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            serde_json::from_str::<Value>(lines[0]).unwrap(),
            json!({"agentbox":"running","turn":1,"agent":"claude"})
        );
        assert_eq!(lines[1], "{broken");
        assert_eq!(lines[2], r#"{"agentbox":"done"}"#);
    }
}

#[test]
fn supervise_reports_turn_timeout() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    symlink("/bin/sh", dir.join("claude")).unwrap();
    fs::write(dir.join("prompt"), "task").unwrap();
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_agentbox"))
        .env_remove("AGENTBOX_MODEL")
        .env_remove("AGENTBOX_EFFORT")
        .current_dir(dir)
        .env("HOME", dir)
        .env("PATH", dir)
        .env("AGENTBOX_OUT", dir.join("out"))
        .args([
            "__supervise",
            "1",
            "1",
            "fresh",
            "prompt",
            "claude",
            "-c",
            "exec /bin/sleep 10",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let event: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(event, json!({"agentbox": "turn_timeout", "turn": 1}));
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[test]
fn supervise_incomplete_run() {
    // A successful final turn without DONE must reach the CLI as incomplete.
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    symlink("/bin/sh", dir.join("claude")).unwrap();
    fs::write(dir.join("prompt"), "task").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_agentbox"))
        .env_remove("RUST_LOG")
        .env_remove("AGENTBOX_MODEL")
        .env_remove("AGENTBOX_EFFORT")
        .current_dir(dir)
        .env("HOME", dir)
        .env("PATH", dir)
        .env("AGENTBOX_OUT", dir.join("out"))
        .args([
            "__supervise",
            "1",
            "5",
            "fresh",
            "prompt",
            "claude",
            "-c",
            ":",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}
