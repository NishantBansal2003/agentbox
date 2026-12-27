//! Exercise the guest entry point using fake providers.

use crate::common::{Action, Sandbox, Step};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, Instant};

const SESSION: &str = "b0043530-ee60-4cd2-9d06-871d2be1b637";
const FRESH: &[&str] = &["__supervise", "1", "5", "fresh", "prompt", "claude"];
const RUNNING: &str = "{\"agentbox\":\"running\",\"agent\":\"claude\",\"turn\":1,\"turns\":1}\n";
const NOTE: &str = "You are running inside an Agentbox virtual \
machine. HTTPS connections pass through a proxy whose certificate authority \
this machine trusts in /etc/ssl/certs/ca-certificates.crt. Containers and \
Docker builds do not trust it until you give them that file, for example as \
a read-only volume or by copying it into the image. /tmp is memory-backed and \
cleared when the machine stops. Only $AGENTBOX_OUT is kept after cleanup. \
Save all results there, including patches, crashes and reproducers. Keep \
plans, notes, logs and build output in /workspace/scratch, which survives \
stops and resumes. Keep PROGRESS.md, BLOCKERS.md and DONE in $AGENTBOX_OUT. \
Before creating DONE, review $AGENTBOX_OUT, add missing results, keep every \
file the results refer to and remove leftover working files. Follow any \
file locations specified in the task prompt.";

const CLAUDE_RESUME: &[&str] = &[
    "-p",
    "--dangerously-skip-permissions",
    "--setting-sources",
    "",
    "--strict-mcp-config",
    "--output-format",
    "stream-json",
    "--verbose",
    "--resume",
    SESSION,
];
const CODEX_RESUME: &[&str] = &[
    "exec",
    "resume",
    "-c",
    "forced_login_method=chatgpt",
    "-c",
    "cli_auth_credentials_store=file",
    "--ignore-user-config",
    "--skip-git-repo-check",
    "--dangerously-bypass-approvals-and-sandbox",
    "--json",
    SESSION,
    "-",
];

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
fn supervise_accepts_subscription_despite_nonzero_status() {
    let root = Sandbox::new();
    fs::write(root.path().join("prompt"), "task").unwrap();
    let mut auth = subscription();
    auth.code = 9;
    auth.stderr = b"auth diagnostic\n".to_vec();
    root.expect(&auth);
    let turn = root.expect(&Step::new("claude", Action::Done, 0));
    let mut command = root.command(FRESH);
    let removed = [
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "CODEX_ACCESS_TOKEN",
        "OPENAI_BASE_URL",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ];
    for key in removed {
        command.env(key, "fixture");
    }
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stdout,
        format!("{RUNNING}{{\"agentbox\":\"done\"}}\n").as_bytes()
    );
    assert_eq!(output.stderr, auth.stderr);
    assert_eq!(root.call(turn).argv, ["--append-system-prompt", NOTE]);
    for index in [0, turn] {
        let env = root.call(index).env;
        for key in removed {
            assert!(!env.contains_key(key), "{index} {key}");
        }
    }
}

#[test]
fn supervise_missing_claude_reports_login_required() {
    let root = Sandbox::new();
    fs::remove_file(root.path().join("bin/claude")).unwrap();
    let output = root.run(FRESH);
    assert_eq!(output.status.code(), Some(77));
    assert_eq!(output.stdout, b"{\"agentbox\":\"login_required\"}\n");
    assert!(
        output
            .stderr
            .starts_with(b"WARN  [agentbox::runner] cannot run claude auth status: "),
        "{output:?}"
    );
}

#[test]
fn supervise_missing_codex_names_the_program() {
    let root = Sandbox::new();
    fs::remove_file(root.path().join("bin/codex")).unwrap();
    fs::write(root.path().join("prompt"), "task").unwrap();
    let output = root.run(&["__supervise", "1", "5", "fresh", "prompt", "codex"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, RUNNING.replace("claude", "codex").as_bytes());
    assert_eq!(output.stderr, b"ERROR [agentbox] recovery failed: cannot start codex: No such file or directory (os error 2)\n");
}

#[test]
fn supervise_reports_invalid_auth_status() {
    for status_json in [
        r#"{"authMethod":"api_key"}"#,
        r#"{"authMethod":"Claude.ai"}"#,
        r#"{"authMethod":"claude.ai"} {}"#,
        r#"{"authMethod":null}"#,
        r#"{"note":"claude.ai"}"#,
        r#"{"authMethod":"claude.ai""#,
        "",
    ] {
        let root = Sandbox::new();
        let mut auth = subscription();
        auth.stdout = status_json.as_bytes().to_vec();
        root.expect(&auth);
        let output = root.run(FRESH);
        assert_eq!(output.stderr, b"", "{status_json}");
        assert_eq!(output.status.code(), Some(77), "{status_json}: {output:?}");
        assert_eq!(
            output.stdout, b"{\"agentbox\":\"login_required\"}\n",
            "{status_json}"
        );
    }
}

#[test]
fn supervise_auth_event_write_failure() {
    let root = Sandbox::new();
    root.expect(&Step::new("claude", Action::Output, 0));
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let output = root.command(FRESH).stdout(full).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    assert!(
        output
            .stderr
            .starts_with(b"ERROR [agentbox] recovery failed: "),
        "{output:?}"
    );
}

#[test]
fn supervise_invalid_arguments() {
    // Reject malformed settings before opening files or launching an agent.
    let root = Sandbox::new();
    let invalid: &[&[&str]] = &[
        &[][..],
        &["1", "5", "fresh", "prompt"],
        &["0", "5", "fresh", "prompt", "claude"],
        &["65536", "5", "fresh", "prompt", "claude"],
        &["1", "4294967296", "fresh", "prompt", "claude"],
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
        let output = root
            .command(&[])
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
fn supervise_missing_environment() {
    for key in ["HOME", "AGENTBOX_OUT"] {
        let root = Sandbox::new();
        let output = root.command(FRESH).env_remove(key).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{key}");
        assert_eq!(output.stdout, b"", "{key}");
        assert_eq!(
            output.stderr, b"ERROR [agentbox] invalid recovery arguments\n",
            "{key}"
        );
        assert!(!root.path().join("out").exists(), "{key}");
    }
}

#[test]
fn supervise_setup_failure() {
    for (path, started) in [
        ("out", false),
        (".claude-state.json", false),
        ("prompt", true),
        ("bin/claude", true),
    ] {
        let root = Sandbox::new();
        let dir = root.path();
        let mut auth = subscription();
        match path {
            "out" => fs::write(dir.join(path), []).unwrap(),
            ".claude-state.json" => fs::create_dir(dir.join(path)).unwrap(),
            "bin/claude" => {
                fs::write(dir.join("prompt"), "task").unwrap();
                auth.action = Action::RemoveSelf;
            }
            _ => {}
        }
        root.expect(&auth);
        let output = root.run(FRESH);
        assert_eq!(output.status.code(), Some(1), "{path}");
        if path == ".claude-state.json" {
            let error = fs_err::read(dir.join(path)).unwrap_err();
            assert_eq!(
                output.stderr,
                format!("ERROR [agentbox] recovery failed: {error}\n").as_bytes()
            );
        }
        assert_eq!(
            output.stdout,
            if started { RUNNING } else { "" }.as_bytes(),
            "{path}"
        );
        assert!(
            output
                .stderr
                .starts_with(b"ERROR [agentbox] recovery failed: "),
            "{path}: {output:?}"
        );
    }
}

#[test]
fn supervise_applies_optional_model_and_effort() {
    let root = Sandbox::new();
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
        let state = serde_json::to_vec(&SavedSession {
            session: SESSION,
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
            let index = expect_turn(&root, &Step::new(agent, Action::Options, 0));
            let output = root
                .command(&[])
                .env("HOME", root.path().join("home"))
                .env("AGENTBOX_MODEL", model)
                .env("AGENTBOX_EFFORT", effort)
                .args(["__supervise", "1", "5", mode, "prompt", agent])
                .args(flags)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(75), "{agent} {mode}: {output:?}");
            let call = root.call(index);
            let codex_note = format!("developer_instructions=\"{NOTE}\"");
            let mut argv = if agent == "claude" {
                vec!["--append-system-prompt", NOTE]
            } else {
                vec!["-c", codex_note.as_str()]
            };
            argv.extend(match (mode, agent) {
                ("resume", "claude") => CLAUDE_RESUME,
                ("resume", "codex") => CODEX_RESUME,
                _ => flags,
            });
            let mut expected = String::new();
            if !model.is_empty() {
                argv.push("--model=fixture-model");
                expected.push_str("--model=fixture-model\n");
            }
            if !effort.is_empty() {
                argv.extend(effort_arg.split_whitespace());
                expected.push_str(effort_arg);
                expected.push('\n');
            }
            assert_eq!(call.argv, argv, "{agent} {mode} {model} {effort}");
            assert_eq!(call.env["AGENTBOX_MODEL"], model, "{agent} {mode}");
            assert_eq!(call.env["AGENTBOX_EFFORT"], effort, "{agent} {mode}");
            assert_eq!(output.stderr, expected.as_bytes(), "{agent} {mode}");
        }
    }
}

#[test]
fn supervise_passes_environment_note() {
    let root = Sandbox::new();
    let dir = root.path();
    fs::write(dir.join("prompt"), "test\n").unwrap();
    for (agent, flags, note_flag) in [
        ("claude", &["-p"][..], "--append-system-prompt"),
        ("codex", &["exec", "--json", "-"][..], "-c"),
    ] {
        for mode in ["fresh", "resume"] {
            let index = expect_turn(&root, &Step::new(agent, Action::Note, 0));
            let output = root
                .command(&[])
                .env("HOME", root.path().join("home"))
                .args(["__supervise", "1", "5", mode, "prompt", agent])
                .args(flags)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(75), "{agent} {mode}");
            assert_eq!(
                output.stdout,
                RUNNING.replace("claude", agent).as_bytes(),
                "{agent} {mode}"
            );
            let codex_note = format!("developer_instructions=\"{NOTE}\"");
            let note_arg = if agent == "codex" { &codex_note } else { NOTE };
            assert_eq!(
                root.call(index).argv,
                [&[note_flag, note_arg][..], flags].concat(),
                "{agent} {mode}"
            );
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
    let root = Sandbox::new();
    let dir = root.path();
    fs::write(dir.join("prompt"), "literal $HOME\n").unwrap();
    let session = SESSION;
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
        let mut step = Step::new("claude", Action::Resume, 0);
        step.stdout = b"{broken\n".to_vec();
        let index = expect_turn(&root, &step);
        let output = root
            .command(&[])
            .env("HOME", root.path().join("home"))
            .args(["__supervise", "1", "5", "resume", "prompt", "claude", "-p"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let flags = if args.is_empty() {
            &["-p"][..]
        } else {
            CLAUDE_RESUME
        };
        assert_eq!(
            root.call(index).argv,
            [&["--append-system-prompt", NOTE][..], flags].concat(),
            "{state}"
        );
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
fn supervise_saves_session_and_streams_literal_bytes() {
    let root = Sandbox::new();
    fs::write(root.path().join("prompt"), b"prompt\xff").unwrap();
    let mut step = Step::new("claude", Action::Output, 0);
    step.stdout = include_bytes!("../fixtures/claude-session-init.jsonl").to_vec();
    step.stdout.extend_from_slice(b"\xffnot JSON");
    let index = expect_turn(&root, &step);
    let output = root
        .command(FRESH)
        .args(["--help", "", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        root.call(index).argv,
        ["--append-system-prompt", NOTE, "--help", "", "--json"]
    );
    assert_eq!(output.status.code(), Some(75));
    assert_eq!(output.stdout, [RUNNING.as_bytes(), &step.stdout].concat());
    assert_eq!(output.stderr, b"");
    assert_eq!(
        fs::read_to_string(root.path().join(".claude-state.json")).unwrap(),
        format!(r#"{{"session":"{SESSION}"}}"#)
    );
    assert!(!root.path().join(".codex-state.json").exists());
}

#[test]
fn supervise_existing_done_skips_prompt_and_provider() {
    let root = Sandbox::new();
    fs::create_dir(root.path().join("out")).unwrap();
    fs::write(root.path().join("out/DONE"), []).unwrap();
    fs::create_dir(root.path().join(".claude-state.json")).unwrap();
    let output = root.run(FRESH);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"");
    assert_eq!(output.stderr, b"");
}

#[test]
fn supervise_classifies_only_the_diagnostic_tail() {
    const TAIL: usize = 4096;
    let login = b"not logged in";
    for (extra, code, event) in [
        (0, 77, r#"{"agentbox":"login_required"}"#),
        (1, 1, r#"{"agentbox":"turn_failed","turn":1}"#),
    ] {
        let root = Sandbox::new();
        fs::write(root.path().join("prompt"), "task").unwrap();
        let mut step = Step::new("claude", Action::Output, 1);
        step.stderr = login.to_vec();
        step.stderr.resize(TAIL + extra, b'x');
        let index = expect_turn(&root, &step);
        let output = root.run(FRESH);
        assert_eq!(
            root.call(index).argv,
            ["--append-system-prompt", NOTE],
            "{extra}"
        );
        assert_eq!(output.status.code(), Some(code), "{extra}");
        assert_eq!(
            output.stdout,
            format!("{RUNNING}{event}\n").as_bytes(),
            "{extra}"
        );
        assert_eq!(output.stderr, step.stderr, "{extra}");
    }
}

#[test]
fn supervise_reports_turn_timeout() {
    let root = Sandbox::new();
    let dir = root.path();
    let index = expect_turn(&root, &Step::new("claude", Action::Timeout, 0));
    fs::write(dir.join("prompt"), "task").unwrap();
    let started = Instant::now();
    let output = root.run(&["__supervise", "1", "1", "fresh", "prompt", "claude"]);
    assert_eq!(root.call(index).argv, ["--append-system-prompt", NOTE]);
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
    let root = Sandbox::new();
    let dir = root.path();
    let index = expect_turn(&root, &Step::new("claude", Action::Output, 0));
    fs::write(dir.join("prompt"), "task").unwrap();
    let output = root.run(FRESH);
    assert_eq!(root.call(index).argv, ["--append-system-prompt", NOTE]);
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

fn subscription() -> Step {
    let mut auth = Step::new("claude", Action::Output, 0);
    auth.stdout = br#"{"authMethod":"claude.ai","loggedIn":true}"#.to_vec();
    auth
}

fn expect_turn(root: &Sandbox, step: &Step) -> usize {
    if step.program == "claude" {
        root.expect(&subscription());
    }
    root.expect(step)
}
