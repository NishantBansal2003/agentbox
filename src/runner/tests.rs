//! Test turn recovery, quota waits, session reuse and backoff.

use super::*;
use std::fs;
use std::time::Duration;
use tempfile::TempDir;

const SESSION: &str = "b0043530-ee60-4cd2-9d06-871d2be1b637";
const INCOMPLETE: u8 = 75;
const COUNT_TURNS: &str = r#"n=$(( $(/bin/cat "$AGENTBOX_OUT/turns" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$AGENTBOX_OUT/turns""#;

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
    assert_eq!(fixture.run_claude("exit 0", 1), (INCOMPLETE, vec![220]));
}

#[test]
fn run_turns_claude_resume() {
    let mut fixture = RunFixture::new();
    let init = format!(
        r#"test "$(/bin/cat)" = 'literal $HOME'
echo '{{"type":"system","subtype":"init","session_id":"{SESSION}"}}'"#
    );
    assert_eq!(fixture.run_claude(&init, 1), (INCOMPLETE, vec![]));
    fixture.mode = SessionMode::Fresh;
    assert_eq!(
        fixture.run_claude(r#"shift 2; test "$*" = "-p""#, 1),
        (INCOMPLETE, vec![])
    );
    fixture.mode = SessionMode::Resume;
    let args = Agent::Claude.start_args().join(" ");
    let finish = format!(
        r#"shift 2; test "$*" = "{args} --resume {SESSION}"
/bin/touch "$AGENTBOX_OUT/DONE""#
    );
    assert_eq!(fixture.run_claude(&finish, 1), (0, vec![]));
    assert_eq!(fixture.run_claude("exit 9", 1), (0, vec![]));
}

#[test]
fn run_turns_codex_resume() {
    let fixture = RunFixture::new();
    let run_codex = |body: &str| {
        fixture.run_provider(Agent::Codex, &["exec", "--json", "-"], body, 1, io::sink())
    };
    for (kind, id) in [
        ("thread.started", "--help"),
        ("item.completed", SESSION),
        ("thread.started", SESSION),
    ] {
        let event_script = format!(
            r#"shift 2; test "$*" = "exec --json -"
echo '{{"type":"{kind}","thread_id":"{id}"}}'"#
        );
        assert_eq!(run_codex(&event_script), (INCOMPLETE, vec![]));
    }
    let resumed = format!(
        r#"shift 2; test "$*" = "exec resume -c forced_login_method=chatgpt -c cli_auth_credentials_store=file --ignore-user-config --skip-git-repo-check --dangerously-bypass-approvals-and-sandbox --json {SESSION} -""#
    );
    assert_eq!(run_codex(&resumed), (INCOMPLETE, vec![]));
}

#[test]
fn run_turns_provider_events() {
    let fixture = RunFixture::new();
    let body = format!(
        r#"echo '{{"type":"system","subtype":"other","session_id":"{SESSION}"}}'
echo '{{"type":"error","message":"temporary"}}'
echo '{{"type":"turn.completed"}}'"#
    );
    assert_eq!(fixture.run_claude(&body, 1), (INCOMPLETE, vec![]));
    assert_eq!(
        fixture.run_claude(r#"shift 2; test "$#" = 1"#, 1),
        (INCOMPLETE, vec![])
    );
}

#[test]
fn run_turns_transcript_quotes_errors() {
    let body = r#"echo '{"type":"item.completed","text":"invalid API key"}'
echo '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning"}}'
echo '{"type":"result","is_error":false,"result":"usage limit"}'
echo 'too many requests' >&2"#;
    assert_eq!(RunFixture::new().run_claude(body, 1), (INCOMPLETE, vec![]));
}

#[test]
fn run_turns_error_after_successful_exit() {
    let body = r#"echo '{"type":"result","is_error":true}'"#;
    assert_eq!(RunFixture::new().run_claude(body, 1), (1, vec![]));
}

#[test]
fn run_turns_timeout() {
    let mut fixture = RunFixture::new();
    fixture.timeout = Duration::from_millis(50);
    assert_eq!(fixture.run_claude("/bin/sleep 30", 1), (1, vec![]));
}

#[test]
fn run_turns_login_required() {
    const LOGIN: u8 = 77;
    for body in [
        r#"echo '{"type":"turn.failed","error":{"code":"invalid_api_key"}}'"#,
        "echo 'Not logged in' >&2; exit 1",
    ] {
        let mut output = Vec::new();
        let result = RunFixture::new().run_provider(Agent::Claude, &["-p"], body, 3, &mut output);
        assert_eq!(result, (LOGIN, vec![]));
        let statuses = std::str::from_utf8(&output).unwrap();
        assert_eq!(
            statuses.lines().last(),
            Some(r#"{"agentbox":"login_required"}"#),
            "{body}"
        );
    }
}

#[test]
fn run_turns_quota_rejection() {
    let body = r#"if test -f "$AGENTBOX_OUT/limited"; then exit 0; fi
/bin/touch "$AGENTBOX_OUT/limited"
echo '{"type":"turn.failed","error":{"code":"usage_limit_reached","resets_at":1300}}'"#;
    assert_eq!(
        RunFixture::new().run_claude(body, 1),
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
        let body = format!(
            r#"if test -f "$AGENTBOX_OUT/limited"; then exit 0; fi
/bin/touch "$AGENTBOX_OUT/limited"
echo '{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","resetsAt":{reset}}}}}'"#
        );
        assert_eq!(
            RunFixture::new().run_claude(&body, 1),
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
        let body = format!(
            r#"if test -f "$AGENTBOX_OUT/limited"; then exit 0; fi
/bin/touch "$AGENTBOX_OUT/limited"
echo '{message}' >&2; exit 1"#
        );
        assert_eq!(
            RunFixture::new().run_claude(&body, 1),
            (INCOMPLETE, vec![wait]),
            "{message}"
        );
    }
}

#[test]
fn run_turns_error_backoff() {
    assert_eq!(
        RunFixture::new().run_claude("exit 9", 8),
        (1, vec![60, 120, 240, 480, 960, 1800, 1800])
    );
}

#[test]
fn run_turns_emits_retry_status() {
    let mut output = Vec::new();
    RunFixture::new().run_provider(Agent::Claude, &["-p"], "exit 9", 2, &mut output);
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
    RunFixture::new().run_provider(Agent::Claude, &["-p"], "exit 9", 2, &mut output);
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
        RunFixture::new().run_claude("echo text", 4),
        (INCOMPLETE, vec![10, 10, 1800])
    );
}

#[test]
fn run_turns_progress_update_restores_the_turn_budget() {
    let body = format!(
        r#"{COUNT_TURNS}; if [ "$n" = 2 ]; then /bin/touch "$AGENTBOX_OUT/PROGRESS.md"; fi"#
    );
    assert_eq!(
        RunFixture::new().run_claude(&body, 3),
        (INCOMPLETE, vec![10, 10, 10, 10])
    );
}

#[test]
fn run_turns_progress_update_restarts_error_backoff() {
    let body = format!(
        r#"{COUNT_TURNS}; if [ "$n" = 2 ]; then /bin/touch "$AGENTBOX_OUT/PROGRESS.md"; fi; exit 9"#
    );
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
            backoff.next_delay(false, duration, true),
            ("continuing", 10),
            "{duration:?}"
        );
    }
    assert_eq!(backoff.next_delay(false, short, true), ("stalled", 1800));
}

impl RunFixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("prompt"), "literal $HOME").unwrap();
        Self {
            root,
            mode: SessionMode::Resume,
            timeout: Duration::from_secs(5),
        }
    }

    fn run_claude(&self, body: &str, attempts: u16) -> (u8, Vec<u64>) {
        self.run_provider(Agent::Claude, &["-p"], body, attempts, io::sink())
    }

    fn run_provider(
        &self,
        agent: Agent,
        args: &[&str],
        body: &str,
        attempts: u16,
        output: impl Write,
    ) -> (u8, Vec<u64>) {
        let sandbox_dir = self.root.path();
        let launch = || {
            let mut shell = Command::new("/bin/sh");
            shell
                .env_clear()
                .env("PATH", sandbox_dir)
                .current_dir(sandbox_dir)
                .args(["-euc", body, agent.name()]);
            shell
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
        (code, waits)
    }
}
