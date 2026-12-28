//! Exercise the guest entry point using fake providers.

use crate::common::{Action, Sandbox, Step};
use serde::Serialize;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, Instant};

const SESSION: &str = "b0043530-ee60-4cd2-9d06-871d2be1b637";
const FRESH: &[&str] = &["__supervise", "1", "5", "prompt", "claude"];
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

const CLAUDE_START: &[&str] = &[
    "-p",
    "--dangerously-skip-permissions",
    "--setting-sources",
    "",
    "--strict-mcp-config",
    "--output-format",
    "stream-json",
    "--verbose",
];
const CODEX_START: &[&str] = &[
    "exec",
    "-c",
    "forced_login_method=chatgpt",
    "-c",
    "cli_auth_credentials_store=file",
    "--ignore-user-config",
    "--skip-git-repo-check",
    "--dangerously-bypass-approvals-and-sandbox",
    "--json",
    "-",
];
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

#[test]
fn supervise_accepts_subscription_despite_nonzero_status() {
    let root = Sandbox::new();
    fs::write(root.path().join("prompt"), "task").unwrap();
    let mut auth = subscription();
    auth.code = 9;
    auth.stderr = b"auth diagnostic\n".to_vec();
    root.expect(&auth);
    let turn = root.expect(&Step::new("claude", Action::Done, 0));
    let mut command = root.command(&["__supervise", "2", "5", "prompt", "claude"]);
    command.env_remove("HOME");
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stdout,
        b"{\"agentbox\":\"running\",\"agent\":\"claude\",\"turn\":1,\"turns\":2}\n\
          {\"agentbox\":\"done\"}\n"
    );
    assert_eq!(output.stderr, auth.stderr);
    assert_eq!(
        root.call(turn).argv,
        [&["--append-system-prompt", NOTE][..], CLAUDE_START].concat()
    );
}

#[test]
fn supervise_removes_provider_overrides_from_preflight_and_turn() {
    let root = Sandbox::new();
    fs::write(root.path().join("prompt"), "task").unwrap();
    let turn = expect_turn(&root, &Step::new("claude", Action::Done, 0));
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
    assert_eq!(output.stderr, b"");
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
    let output = root.run(&["__supervise", "1", "5", "prompt", "codex"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, RUNNING.replace("claude", "codex").as_bytes());
    assert_eq!(output.stderr, b"ERROR [agentbox] recovery failed: cannot start codex: No such file or directory (os error 2)\n");
}

#[test]
fn supervise_recognizes_signed_out_providers() {
    for agent in ["claude", "codex"] {
        let home = Sandbox::new();
        fs::write(home.path().join("prompt"), "hello").unwrap();
        let mut step = Step::new(agent, Action::Output, 1);
        let mut expected = String::new();
        if agent == "claude" {
            step.stdout = include_bytes!("../fixtures/claude-2.1.357-signed-out.json").to_vec();
        } else {
            step.stderr = include_bytes!("../fixtures/codex-0.180.0-signed-out.stderr").to_vec();
            expected = RUNNING.replace("claude", agent);
        }
        let index = home.expect(&step);
        let output = home.run(&["__supervise", "1", "5", "prompt", agent]);
        if agent == "codex" {
            let note = format!("developer_instructions=\"{NOTE}\"");
            assert_eq!(
                home.call(index).argv,
                [&["-c", &note][..], CODEX_START].concat()
            );
        }
        expected.push_str("{\"agentbox\":\"login_required\"}\n");
        assert_eq!(output.status.code(), Some(77), "{agent}");
        assert_eq!(output.stdout, expected.as_bytes(), "{agent}");
        assert_eq!(output.stderr, step.stderr, "{agent}");
    }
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
    let invalid: &[(&[&str], &str)] = &[
        (&[], "the following required arguments were not provided:"),
        (
            &["1", "5", "prompt"],
            "the following required arguments were not provided:",
        ),
        (
            &["0", "5", "prompt", "claude"],
            "invalid value '0' for '<ATTEMPTS>'",
        ),
        (
            &["65536", "5", "prompt", "claude"],
            "invalid value '65536' for '<ATTEMPTS>'",
        ),
        (
            &["1", "4294967296", "prompt", "claude"],
            "invalid value '4294967296' for '<TIMEOUT_SECONDS>'",
        ),
        (
            &["1", "0", "prompt", "claude"],
            "invalid value '0' for '<TIMEOUT_SECONDS>'",
        ),
        (
            &["1", "5", "prompt", "claude", "-p"],
            "unexpected argument '-p'",
        ),
        (
            &["1", "5", "prompt", "other"],
            "invalid value 'other' for '<AGENT>'",
        ),
        (
            &["1", "5", "prompt", "CLAUDE"],
            "invalid value 'CLAUDE' for '<AGENT>'",
        ),
    ];
    let mut malformed = ["1", "5", "prompt"].map(OsStr::new).to_vec();
    malformed.push(OsStr::from_bytes(b"\xff"));
    let invalid = invalid
        .iter()
        .map(|(args, reason)| (args.iter().map(OsStr::new).collect::<Vec<_>>(), *reason))
        .chain([(malformed, "invalid value '�' for '<AGENT>'")]);
    for (args, reason) in invalid {
        let output = root
            .command(&[])
            .env("HOME", root.path().join("home"))
            .arg("__supervise")
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(output.stdout, b"", "{args:?}");
        assert!(
            output
                .stderr
                .starts_with(format!("error: {reason}").as_bytes()),
            "{args:?}"
        );
        assert!(!root.path().join("home").exists(), "{args:?}");
        assert!(!root.path().join("out").exists(), "{args:?}");
    }
}

#[test]
fn supervise_missing_environment() {
    let root = Sandbox::new();
    let output = root
        .command(FRESH)
        .env_remove("AGENTBOX_OUT")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    assert_eq!(output.stderr, b"ERROR [agentbox] missing AGENTBOX_OUT\n");
    assert!(!root.path().join("out").exists());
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
        let missing = std::io::Error::from_raw_os_error(2);
        let reason = match path {
            "out" => {
                fs::write(dir.join(path), []).unwrap();
                fs_err::create_dir_all(dir.join(path))
                    .unwrap_err()
                    .to_string()
            }
            ".claude-state.json" => {
                fs::create_dir(dir.join(path)).unwrap();
                fs_err::read(dir.join(path)).unwrap_err().to_string()
            }
            "bin/claude" => {
                fs::write(dir.join("prompt"), "task").unwrap();
                auth.action = Action::RemoveSelf;
                format!("cannot start claude: {missing}")
            }
            "prompt" => format!("failed to open file `prompt`: {missing}"),
            _ => unreachable!(),
        };
        root.expect(&auth);
        let output = root.run(FRESH);
        assert_eq!(output.status.code(), Some(1), "{path}");
        assert_eq!(
            output.stderr,
            format!("ERROR [agentbox] recovery failed: {reason}\n").as_bytes(),
            "{path}"
        );
        assert_eq!(
            output.stdout,
            if started { RUNNING } else { "" }.as_bytes(),
            "{path}"
        );
    }
}

#[test]
fn supervise_applies_optional_model_and_effort() {
    let root = Sandbox::new();
    let dir = root.path();
    fs::write(dir.join("prompt"), "test\n").unwrap();
    for (agent, flags, effort_arg) in [
        ("claude", CLAUDE_START, "--effort=high"),
        ("codex", CODEX_START, "-c model_reasoning_effort=high"),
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
            let mut step = Step::new(agent, Action::Output, 0);
            step.stderr = b"agent diagnostic\n".to_vec();
            let index = expect_turn(&root, &step);
            let mut command = root.command(&["__supervise", "1", "5", "prompt", agent]);
            if mode == "resume" {
                command.arg("--resume-session");
            }
            if !model.is_empty() {
                command.env("AGENTBOX_MODEL", model);
            }
            if !effort.is_empty() {
                command.env("AGENTBOX_EFFORT", effort);
            }
            let output = command.output().unwrap();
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
            if !model.is_empty() {
                argv.push("--model=fixture-model");
            }
            if !effort.is_empty() {
                argv.extend(effort_arg.split_whitespace());
            }
            assert_eq!(call.argv, argv, "{agent} {mode} {model} {effort}");
            assert_eq!(
                call.env.get("AGENTBOX_MODEL").map(String::as_str),
                (!model.is_empty()).then_some(model),
                "{agent} {mode}"
            );
            assert_eq!(
                call.env.get("AGENTBOX_EFFORT").map(String::as_str),
                (!effort.is_empty()).then_some(effort),
                "{agent} {mode}"
            );
            assert_eq!(output.stderr, step.stderr, "{agent} {mode}");
        }
    }
}

#[test]
fn supervise_passes_environment_note() {
    let root = Sandbox::new();
    let dir = root.path();
    fs::write(dir.join("prompt"), "test\n").unwrap();
    for (agent, flags, note_flag) in [
        ("claude", CLAUDE_START, "--append-system-prompt"),
        ("codex", CODEX_START, "-c"),
    ] {
        for mode in ["fresh", "resume"] {
            let mut step = Step::new(agent, Action::Output, 0);
            step.stderr = b"agent diagnostic\n".to_vec();
            let index = expect_turn(&root, &step);
            let output = root
                .command(&[])
                .env("HOME", root.path().join("home"))
                .args(["__supervise", "1", "5", "prompt", agent])
                .args((mode == "resume").then_some("--resume-session"))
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
            assert_eq!(output.stderr, step.stderr, "{agent} {mode}");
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
    let saved = serde_json::to_string(&SavedSession {
        session: SESSION,
        reset: Some(1),
    })
    .unwrap();
    for (state, flags) in [
        (saved.as_str(), CLAUDE_RESUME),
        ("[]", CLAUDE_START),
        ("{\"session\":", CLAUDE_START),
        (r#"{"session":"--help"}"#, CLAUDE_START),
    ] {
        fs::write(dir.join(".claude-state.json"), state).unwrap();
        let mut step = Step::new("claude", Action::Done, 0);
        step.stderr = b"agent diagnostic\n".to_vec();
        step.stdout = b"{broken\n".to_vec();
        let index = expect_turn(&root, &step);
        let output = root
            .command(&[])
            .env("HOME", root.path().join("home"))
            .args([
                "__supervise",
                "1",
                "5",
                "prompt",
                "claude",
                "--resume-session",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            root.call(index).argv,
            [&["--append-system-prompt", NOTE][..], flags].concat(),
            "{state}"
        );
        assert_eq!(output.stderr, step.stderr, "{state}");
        assert!(!dir.join("home").exists());
        fs::remove_file(dir.join("out/DONE")).unwrap();
        assert_eq!(
            output.stdout,
            format!("{RUNNING}{{broken\n{{\"agentbox\":\"done\"}}\n").as_bytes(),
            "{state}"
        );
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
    let output = root.run(FRESH);
    assert_eq!(
        root.call(index).argv,
        [&["--append-system-prompt", NOTE][..], CLAUDE_START].concat()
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
            [&["--append-system-prompt", NOTE][..], CLAUDE_START].concat(),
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
    let output = root.run(&["__supervise", "1", "1", "prompt", "claude"]);
    assert_eq!(
        root.call(index).argv,
        [&["--append-system-prompt", NOTE][..], CLAUDE_START].concat()
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        output.stdout,
        format!("{RUNNING}{{\"agentbox\":\"turn_timeout\",\"turn\":1}}\n").as_bytes()
    );
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[test]
fn supervise_incomplete_run() {
    for symlink in [false, true] {
        let root = Sandbox::new();
        let dir = root.path();
        if symlink {
            fs::create_dir(dir.join("out")).unwrap();
            std::os::unix::fs::symlink("../prompt", dir.join("out/DONE")).unwrap();
        }
        let index = expect_turn(&root, &Step::new("claude", Action::Output, 0));
        fs::write(dir.join("prompt"), "task").unwrap();
        let output = root.run(FRESH);
        assert_eq!(
            output.status.code(),
            Some(75),
            "symlink={symlink}: {output:?}"
        );
        assert_eq!(
            root.call(index).argv,
            [&["--append-system-prompt", NOTE][..], CLAUDE_START].concat(),
            "symlink={symlink}"
        );

        assert!(output.stderr.is_empty(), "symlink={symlink}: {output:?}");
    }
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
