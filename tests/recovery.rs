//! Exercise the guest entry point using fake providers.

use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Checkpoint input written before starting the test supervisor.
#[derive(Serialize)]
struct SavedSession {
    /// Provider session ID expected in the resume command.
    session: &'static str,
    /// Optional quota-reset deadline in Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    reset: Option<u64>,
}

/// Supervisor output fields checked by recovery tests.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StatusEvent {
    /// Supervisor phase reported for the turn.
    agentbox: String,
    /// Number of the turn that emitted the event.
    turn: u16,
    /// Provider name when the event includes it.
    agent: Option<String>,
    /// Turn limit when the event starts a turn.
    turns: Option<u16>,
}

#[test]
fn check_claude_auth_accepts_subscription() {
    let output = run_claude_auth(r#"{"authMethod":"claude.ai","loggedIn":true}"#);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"");
}

#[test]
fn check_claude_auth_reports_invalid_status() {
    for status_json in [
        r#"{"authMethod":"api_key"}"#,
        r#"{"authMethod":null}"#,
        r#"{"note":"claude.ai"}"#,
        r#"["claude.ai"]"#,
        r#"{"authMethod":"claude.ai""#,
        "",
    ] {
        let output = run_claude_auth(status_json);
        assert_eq!(output.status.code(), Some(77), "{status_json}: {output:?}");
        assert_eq!(
            output.stdout, b"{\"agentbox\":\"login_required\"}\n",
            "{status_json}"
        );
    }
}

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
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            output.stderr, b"ERROR [agentbox] invalid recovery arguments\n",
            "{args:?}"
        );
        assert!(!root.path().join("home").exists(), "{args:?}");
        assert!(!root.path().join("out").exists(), "{args:?}");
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
        let state = serde_json::to_vec(&SavedSession {
            session: "b0043530-ee60-4cd2-9d06-871d2be1b637",
            reset: None,
        })
        .unwrap();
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
fn supervise_passes_environment_note() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::write(dir.join("prompt"), "test\n").unwrap();
    for (agent, flags, note_flag) in [
        ("claude", &["-p"][..], "--append-system-prompt"),
        ("codex", &["exec", "--json", "-"][..], "-c"),
    ] {
        let executable = dir.join(agent);
        fs::write(
            &executable,
            r#"#!/bin/sh
printf '%s\n%s\n' "$1" "$2" >&2
"#,
        )
        .unwrap();
        fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
        for mode in ["fresh", "resume"] {
            let output = Command::new(env!("CARGO_BIN_EXE_agentbox"))
                .env_remove("RUST_LOG")
                .current_dir(dir)
                .env("HOME", dir)
                .env("PATH", dir)
                .env("AGENTBOX_OUT", dir.join("out"))
                .args(["__supervise", "1", "5", mode, "prompt", agent])
                .args(flags)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            let (flag, note) = stderr.split_once('\n').unwrap();
            assert_eq!(flag, note_flag, "{agent} {mode}: {stderr}");
            assert!(
                note.contains("/etc/ssl/certs/ca-certificates.crt")
                    && note.contains("/tmp is memory-backed"),
                "{agent} {mode}: {stderr}"
            );
            if agent == "codex" {
                assert!(
                    note.starts_with("developer_instructions=\""),
                    "{mode}: {stderr}"
                );
            }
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
    let saved = serde_json::to_string(&SavedSession {
        session,
        reset: Some(1),
    })
    .unwrap();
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
            serde_json::from_str::<StatusEvent>(lines[0]).unwrap(),
            StatusEvent {
                agentbox: "running".into(),
                turn: 1,
                agent: Some("claude".into()),
                turns: Some(1),
            }
        );
        assert_eq!(lines[1], "{broken");
        assert_eq!(lines[2], r#"{"agentbox":"done"}"#);
    }
}

#[test]
fn supervise_reports_turn_timeout() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    write_shell_agent(&dir.join("claude"));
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
    let event: StatusEvent = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(
        event,
        StatusEvent {
            agentbox: "turn_timeout".into(),
            turn: 1,
            agent: None,
            turns: None,
        }
    );
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[test]
fn supervise_incomplete_run() {
    // A successful final turn without DONE must reach the CLI as incomplete.
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    write_shell_agent(&dir.join("claude"));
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

fn run_claude_auth(status_json: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agentbox"))
        .arg("__check-claude-auth")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(status_json.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// Write a fake agent that skips the environment note and runs its shell
/// arguments.
fn write_shell_agent(path: &Path) {
    fs::write(path, "#!/bin/sh\nshift 2\nexec /bin/sh \"$@\"\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
