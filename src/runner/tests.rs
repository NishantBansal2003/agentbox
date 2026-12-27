//! Test turn recovery, quota waits, session reuse and backoff.

use super::*;
use crate::scenario::{self, Action, Step};
use std::fs;
use std::time::Duration;
use tempfile::TempDir;

const SESSION: &str = "b0043530-ee60-4cd2-9d06-871d2be1b637";
const INCOMPLETE: u8 = 75;

struct RunFixture {
    root: TempDir,
    mode: SessionMode,
    timeout: Duration,
}

#[test]
fn run_turns_saved_limit() {
    let fixture = RunFixture::new();
    let checkpoint_path = fixture.root.path().join(".claude-state.json");
    Checkpoint::load(checkpoint_path)
        .unwrap()
        .set_reset(Some(1220))
        .unwrap();
    assert_eq!(fixture.run_claude(&[exit(0)], 1), (INCOMPLETE, vec![220]));
}

#[test]
fn run_turns_claude_resume() {
    let mut fixture = RunFixture::new();
    let init = event(include_str!(
        "../../tests/fixtures/claude-session-init.jsonl"
    ));
    assert_eq!(fixture.run_claude(&[init], 1), (INCOMPLETE, vec![]));
    fixture.mode = SessionMode::Fresh;
    assert_eq!(fixture.run_claude(&[exit(0)], 1), (INCOMPLETE, vec![]));
    assert_eq!(fixture.flags(1), ["-p"]);
    fixture.mode = SessionMode::Resume;
    let finish = Step::new("claude", Action::Done, 0);
    assert_eq!(fixture.run_claude(&[finish], 1), (0, vec![]));
    let mut args = Agent::Claude.start_args().to_vec();
    args.extend(["--resume", SESSION]);
    assert_eq!(fixture.flags(2), args);
    assert_eq!(fixture.run_claude(&[], 1), (0, vec![]));
}

#[test]
fn run_turns_codex_resume() {
    let fixture = RunFixture::new();
    let run_codex = |step| {
        fixture.run_provider(
            Agent::Codex,
            &["exec", "--json", "-"],
            &[step],
            1,
            io::sink(),
        )
    };
    for (index, (kind, id)) in [
        ("thread.started", "--help"),
        ("item.completed", SESSION),
        ("thread.started", SESSION),
    ]
    .into_iter()
    .enumerate()
    {
        let mut step = Step::new("codex", Action::Output, 0);
        step.stdout = format!(r#"{{"type":"{kind}","thread_id":"{id}"}}"#).into_bytes();
        assert_eq!(run_codex(step), (INCOMPLETE, vec![]), "{kind} {id}");
        assert_eq!(fixture.flags(index), ["exec", "--json", "-"], "{kind} {id}");
    }
    assert_eq!(
        run_codex(Step::new("codex", Action::Output, 0)),
        (INCOMPLETE, vec![])
    );
    assert_eq!(
        fixture.flags(3),
        [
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
            "-"
        ]
    );
}

#[test]
fn run_turns_provider_events() {
    let fixture = RunFixture::new();
    let body = event(&format!(
        r#"{{"type":"system","subtype":"other","session_id":"{SESSION}"}}
{{"type":"error","message":"temporary"}}
{{"type":"turn.completed"}}"#
    ));
    assert_eq!(fixture.run_claude(&[body], 1), (INCOMPLETE, vec![]));
    assert_eq!(fixture.run_claude(&[exit(0)], 1), (INCOMPLETE, vec![]));
    assert_eq!(fixture.flags(1), ["-p"]);
}

#[test]
fn run_turns_transcript_quotes_errors() {
    let mut body = event(
        r#"{"type":"item.completed","text":"invalid API key"}
{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning"}}
{"type":"result","is_error":false,"result":"usage limit"}"#,
    );
    body.stderr = b"too many requests\n".to_vec();
    assert_eq!(
        RunFixture::new().run_claude(&[body], 1),
        (INCOMPLETE, vec![])
    );
}

#[test]
fn run_turns_error_after_successful_exit() {
    let body = event(r#"{"type":"result","is_error":true}"#);
    assert_eq!(RunFixture::new().run_claude(&[body], 1), (1, vec![]));
}

#[test]
fn run_turns_timeout() {
    let mut fixture = RunFixture::new();
    fixture.timeout = Duration::from_millis(50);
    assert_eq!(
        fixture.run_claude(&[Step::new("claude", Action::Timeout, 0)], 1),
        (1, vec![])
    );
}

#[test]
fn run_turns_login_required() {
    const LOGIN: u8 = 77;
    for body in [
        event(r#"{"type":"turn.failed","error":{"code":"invalid_api_key"}}"#),
        diagnostic("Not logged in"),
    ] {
        let mut output = Vec::new();
        let result = RunFixture::new().run_provider(
            Agent::Claude,
            &["-p"],
            std::slice::from_ref(&body),
            3,
            &mut output,
        );
        assert_eq!(result, (LOGIN, vec![]));
        let statuses = std::str::from_utf8(&output).unwrap();
        assert_eq!(
            statuses.lines().last(),
            Some(r#"{"agentbox":"login_required"}"#),
            "{body:?}"
        );
    }
}

#[test]
fn run_turns_quota_rejection() {
    let body =
        event(r#"{"type":"turn.failed","error":{"code":"usage_limit_reached","resets_at":1300}}"#);
    assert_eq!(
        RunFixture::new().run_claude(&[body, exit(0)], 1),
        (INCOMPLETE, vec![420])
    );
}

#[test]
fn run_turns_reset_boundaries() {
    for (reset, wait) in [
        ("null", 1800),
        ("1000", 1800),
        (r#""later""#, 1800),
        ("1900000000000", 1800),
        ("1001", 121),
        ("1001.5", 121),
    ] {
        let body = event(&format!(
            r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","resetsAt":{reset}}}}}"#
        ));
        assert_eq!(
            RunFixture::new().run_claude(&[body, exit(0)], 1),
            (INCOMPLETE, vec![wait]),
            "{reset}"
        );
    }
}

#[test]
fn run_turns_reset_diagnostics() {
    for (message, wait) in [
        ("limit reached|1900000000", 1_900_000_000 - 1000 + 120),
        ("quota exceeded 1900000000", 1800),
    ] {
        let body = diagnostic(message);
        assert_eq!(
            RunFixture::new().run_claude(&[body, exit(0)], 1),
            (INCOMPLETE, vec![wait]),
            "{message}"
        );
    }
}

#[test]
fn run_turns_error_backoff() {
    assert_eq!(
        RunFixture::new().run_claude(&vec![exit(9); 8], 8),
        (1, vec![60, 120, 240, 480, 960, 1800, 1800])
    );
}

#[test]
fn run_turns_emits_retry_status() {
    let mut output = Vec::new();
    RunFixture::new().run_provider(Agent::Claude, &["-p"], &[exit(9), exit(9)], 2, &mut output);
    let statuses = std::str::from_utf8(&output).unwrap();
    assert!(
        statuses
            .lines()
            .any(|line| line == r#"{"agentbox":"retry","until":1060}"#)
    );
}

#[test]
fn run_turns_reports_the_turn_limit_on_each_turn() {
    let mut output = Vec::new();
    RunFixture::new().run_provider(Agent::Claude, &["-p"], &[exit(9), exit(9)], 2, &mut output);
    let starts: Vec<_> = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .filter(|line| line.contains(r#""agentbox":"running""#))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        starts,
        [
            r#"{"agentbox":"running","agent":"claude","turn":1,"turns":2}"#,
            r#"{"agentbox":"running","agent":"claude","turn":2,"turns":2}"#
        ]
    );
}

#[test]
fn run_turns_stalled_turns() {
    assert_eq!(
        RunFixture::new().run_claude(&vec![event("text"); 4], 4),
        (INCOMPLETE, vec![10, 10, 1800])
    );
}

#[test]
fn run_turns_progress_update_restores_the_turn_budget() {
    let mut body = vec![exit(0); 5];
    body[1].action = Action::Progress;
    assert_eq!(
        RunFixture::new().run_claude(&body, 3),
        (INCOMPLETE, vec![10, 10, 10, 10])
    );
}

#[test]
fn run_turns_progress_update_restarts_error_backoff() {
    let mut body = vec![exit(9); 4];
    body[1].action = Action::Progress;
    assert_eq!(
        RunFixture::new().run_claude(&body, 2),
        (1, vec![60, 60, 120])
    );
}

#[test]
fn next_delay_at_stall_boundary() {
    let mut backoff = Backoff::default();
    let short = Backoff::FAST.checked_sub(Duration::from_nanos(1)).unwrap();
    for duration in [short, short, Backoff::FAST, short, short] {
        assert_eq!(
            backoff.next_delay(false, duration, true, 1000),
            (SupervisorEvent::Continuing { until: 1010 }, 10),
            "{duration:?}"
        );
    }
    assert_eq!(
        backoff.next_delay(false, short, true, 1000),
        (SupervisorEvent::Stalled { until: 2800 }, 1800)
    );
}

impl RunFixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        scenario::install(root.path(), &["claude", "codex"]);
        fs::write(root.path().join("prompt"), "literal $HOME").unwrap();
        Self {
            root,
            mode: SessionMode::Resume,
            timeout: Duration::from_secs(5),
        }
    }

    fn run_claude(&self, body: &[Step], attempts: u16) -> (u8, Vec<u64>) {
        self.run_provider(Agent::Claude, &["-p"], body, attempts, io::sink())
    }

    fn run_provider(
        &self,
        agent: Agent,
        args: &[&str],
        body: &[Step],
        attempts: u16,
        output: impl Write,
    ) -> (u8, Vec<u64>) {
        let sandbox_dir = self.root.path();
        let first = self.count();
        for (index, step) in body.iter().enumerate() {
            scenario::queue(sandbox_dir, first + index, step);
        }
        let launch = || {
            let mut command = Command::new(agent.name());
            command
                .env_clear()
                .env("PATH", sandbox_dir.join("bin"))
                .current_dir(sandbox_dir);
            command
        };
        let prompt = sandbox_dir.join("prompt");
        let output_dir = sandbox_dir.join("out");
        let runner = Runner {
            agent,
            args: args
                .iter()
                .map(|argument| String::from(*argument))
                .collect(),
            model: None,
            effort: None,
            prompt,
            output_dir,
            attempts: attempts.try_into().unwrap(),
            timeout: self.timeout,
            mode: self.mode,
            now: || 1000,
        };
        let mut waits = Vec::new();
        let code = runner
            .run_turns(
                launch,
                |delay| {
                    assert!(
                        waits.len() <= usize::from(attempts),
                        "scripted run exceeded its wait budget"
                    );
                    waits.push(delay);
                },
                output,
                io::sink(),
            )
            .unwrap();
        assert_eq!(self.count(), first + body.len());
        for index in first..self.count() {
            let call = scenario::call(sandbox_dir, index);
            assert_eq!(call.program, agent.name());
            assert_eq!(call.stdin, b"literal $HOME");
        }
        (code, waits)
    }

    fn count(&self) -> usize {
        fs::read_to_string(self.root.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn flags(&self, index: usize) -> Vec<String> {
        scenario::call(self.root.path(), index)
            .argv
            .into_iter()
            .skip(2)
            .collect()
    }
}

fn exit(code: u8) -> Step {
    Step::new("claude", Action::Output, code)
}

fn event(text: &str) -> Step {
    let mut step = exit(0);
    step.stdout = format!("{}\n", text.trim_end()).into_bytes();
    step
}

fn diagnostic(text: &str) -> Step {
    let mut step = exit(1);
    step.stderr = format!("{text}\n").into_bytes();
    step
}
