//! Supervise agent turns and recovery inside the task VM.

use self::checkpoint::Checkpoint;
use crate::agent::Agent;
use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::num::{NonZeroU16, NonZeroU32};
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

mod checkpoint;
mod events;
mod process;
pub use events::{LogEvent, Outcome, SupervisorEvent, TokenUsage};

/// Hidden CLI entry point the sandbox uses to start the supervisor.
pub const SUPERVISE_COMMAND: &str = "__supervise";
/// File the agent writes in its output directory when the task is finished.
pub const DONE: &str = "DONE";

/// Failures that prevent the supervisor from returning a task exit status.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// The guest invocation supplied invalid or incomplete supervisor settings.
    #[error("invalid recovery arguments")]
    Arguments,
    /// A run file, provider process or output stream failed.
    #[error("recovery failed: {0}")]
    Io(#[from] io::Error),
}

/// Settings and clock for one invocation of the guest supervisor.
struct Runner {
    /// Provider CLI that runs each turn.
    agent: Agent,
    /// Provider flags used when starting a fresh conversation.
    args: Vec<String>,
    /// Optional provider model override.
    model: Option<String>,
    /// Optional provider reasoning effort override.
    effort: Option<String>,
    /// Guest prompt file opened as stdin for each turn.
    prompt: PathBuf,
    /// Guest path for task artifacts and progress markers.
    output_dir: PathBuf,
    /// Turn budget for this supervisor invocation.
    attempts: NonZeroU16,
    /// Wall-clock limit applied to each provider process group.
    timeout: Duration,
    /// Whether the next turn may reuse a saved conversation.
    mode: SessionMode,
    /// Clock returning Unix seconds for retry and quota deadlines.
    now: fn() -> u64,
}

/// How recovery turns handle a recorded session.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SessionMode {
    /// Start a new conversation on each turn.
    Fresh,
    /// Continue the recorded conversation when available.
    Resume,
}

/// Retry state for consecutive failures or short turns without progress.
#[derive(Default)]
struct Backoff {
    /// Delay in seconds after the most recent consecutive failed turn.
    error_delay: u64,
    /// Consecutive short successful turns without a progress update.
    fast_turns: u16,
}

/// Run the guest supervisor after workspace initialization.
///
/// # Errors
///
/// Returns an error for invalid settings or a run setup or I/O failure.
///
/// # Panics
///
/// Panics if a provider worker panics or a piped stream is missing.
pub fn supervise(args: &[OsString]) -> Result<u8, RunnerError> {
    let runner = Runner::from_environment(args)?;
    Ok(runner.run_turns(
        || Command::new(runner.agent.name()),
        |delay| thread::sleep(Duration::from_secs(delay)),
        io::stdout(),
        io::stderr(),
    )?)
}

impl Runner {
    /// Read the supervisor settings from the internal command and guest
    /// environment.
    ///
    /// # Errors
    ///
    /// Rejects invalid arguments, missing required environment variables
    /// or an agent home that cannot be created.
    fn from_environment(args: &[OsString]) -> Result<Self, RunnerError> {
        let decoded_args = args
            .iter()
            .map(|arg| arg.to_str().ok_or(RunnerError::Arguments))
            .collect::<Result<Vec<_>, _>>()?;
        // The fixed prefix belongs to Agentbox. Forward the remaining flags to
        // the provider when starting a fresh turn.
        let [
            attempt_limit,
            turn_timeout,
            session_mode,
            prompt_path,
            provider,
            provider_flags @ ..,
        ] = decoded_args.as_slice()
        else {
            return Err(RunnerError::Arguments);
        };
        let agent = Agent::parse(provider).ok_or(RunnerError::Arguments)?;
        let mode = SessionMode::parse(session_mode).ok_or(RunnerError::Arguments)?;
        let attempts = attempt_limit.parse().map_err(|_| RunnerError::Arguments)?;
        let seconds: NonZeroU32 = turn_timeout.parse().map_err(|_| RunnerError::Arguments)?;
        let output_dir = env::var_os("AGENTBOX_OUT").ok_or(RunnerError::Arguments)?;
        fs::create_dir_all(env::var_os("HOME").ok_or(RunnerError::Arguments)?)?;
        Ok(Self {
            agent,
            args: provider_flags
                .iter()
                .map(|flag| String::from(*flag))
                .collect(),
            model: env::var("AGENTBOX_MODEL")
                .ok()
                .filter(|model| !model.is_empty()),
            effort: env::var("AGENTBOX_EFFORT")
                .ok()
                .filter(|effort| !effort.is_empty()),
            prompt: prompt_path.into(),
            output_dir: output_dir.into(),
            attempts,
            timeout: Duration::from_secs(seconds.get().into()),
            mode,
            now: || UNIX_EPOCH.elapsed().unwrap_or_default().as_secs(),
        })
    }

    /// Run turns until DONE, a login failure or the retry budget is exhausted.
    ///
    /// # Errors
    ///
    /// Returns an error for inaccessible run files, output or agent processes.
    ///
    /// # Panics
    ///
    /// Panics if a provider worker panics or a piped stream is missing.
    fn run_turns(
        &self,
        launch: impl Fn() -> Command,
        mut sleep: impl FnMut(u64),
        mut output: impl Write,
        mut errors: impl Write + Send,
    ) -> io::Result<u8> {
        let provider_name = self.agent.name();
        let done = self.output_dir.join(DONE);
        let progress = self.output_dir.join("PROGRESS.md");
        let progress_modified_at = || {
            progress
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
        };
        fs::create_dir_all(&self.output_dir)?;
        // Store the checkpoint beside out in the workspace volume. Fresh
        // sessions still honor a saved quota reset.
        let mut checkpoint = Checkpoint::load(
            self.output_dir
                .with_file_name(format!(".{provider_name}-state.json")),
        )?;
        let mut backoff = Backoff::default();
        let mut turn = 1;
        loop {
            if done.is_file() {
                return Ok(0);
            }
            checkpoint.wait_for_reset((self.now)(), &mut sleep, &mut output)?;
            let progress_before_turn = progress_modified_at();
            let turn_started_at = Instant::now();
            SupervisorEvent {
                agentbox: "running",
                agent: Some(provider_name),
                turn: Some(turn),
                ..SupervisorEvent::default()
            }
            .write(&mut output)?;
            let mut provider_command = self.configure_turn_command(launch(), &checkpoint)?;
            let outcome = process::run_turn(
                &mut provider_command,
                self.timeout,
                self.now,
                &mut output,
                &mut errors,
                |log_event| checkpoint.record_session(log_event.resume_session_id()),
            )?;
            let last = turn == self.attempts.get();
            let failed = matches!(outcome, Outcome::Failed | Outcome::TimedOut);
            if failed {
                let reason = if outcome == Outcome::TimedOut {
                    "turn_timeout"
                } else {
                    "turn_failed"
                };
                SupervisorEvent {
                    agentbox: reason,
                    turn: Some(turn),
                    ..SupervisorEvent::default()
                }
                .write(&mut output)?;
            }
            match outcome {
                Outcome::Login => {
                    SupervisorEvent {
                        agentbox: "login_required",
                        ..SupervisorEvent::default()
                    }
                    .write(&mut output)?;
                    return Ok(77);
                }
                Outcome::Limited(until) => {
                    // A quota rejection delays the current turn without
                    // spending a retry.
                    checkpoint.set_reset(Some(until))?;
                    continue;
                }
                Outcome::Success if done.is_file() => {
                    SupervisorEvent {
                        agentbox: "done",
                        ..SupervisorEvent::default()
                    }
                    .write(&mut output)?;
                    return Ok(0);
                }
                Outcome::Success if last => return Ok(75),
                Outcome::Failed | Outcome::TimedOut if last => return Ok(1),
                Outcome::Success | Outcome::Failed | Outcome::TimedOut => {}
            }
            let (phase, delay) = backoff.next_delay(
                failed,
                turn_started_at.elapsed(),
                progress_before_turn == progress_modified_at(),
            );
            SupervisorEvent {
                agentbox: phase,
                until: Some((self.now)() + delay),
                ..SupervisorEvent::default()
            }
            .write(&mut output)?;
            sleep(delay);
            turn += 1;
        }
    }

    /// Apply session, provider and prompt settings to the next turn.
    ///
    /// # Errors
    ///
    /// Returns an error if the prompt cannot be opened.
    fn configure_turn_command(
        &self,
        mut provider_command: Command,
        checkpoint: &Checkpoint,
    ) -> io::Result<Command> {
        provider_command.env("AGENTBOX_OUT", &self.output_dir);
        self.agent.apply_environment_note(&mut provider_command);
        match (self.mode, checkpoint.session_id()) {
            (SessionMode::Resume, Some(session_id)) => {
                self.agent.resume(&mut provider_command, session_id);
            }
            _ => {
                provider_command.args(&self.args);
            }
        }
        if let Some(model) = &self.model {
            provider_command.arg(format!("--model={model}"));
        }
        if let Some(effort) = &self.effort {
            self.agent.apply_effort(&mut provider_command, effort);
        }
        provider_command.stdin(File::open(&self.prompt)?);
        Ok(provider_command)
    }
}

impl SessionMode {
    /// Read the session mode passed by the guest entry point.
    fn parse(value: &str) -> Option<Self> {
        [Self::Fresh, Self::Resume]
            .into_iter()
            .find(|mode| mode.as_str() == value)
    }

    /// Encode the session mode for the internal guest command.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Resume => "resume",
        }
    }
}

impl Backoff {
    /// Short turns without a progress update count toward the stall limit.
    const FAST: Duration = Duration::from_secs(120);

    /// Back off after crashes and repeated short turns without progress.
    fn next_delay(
        &mut self,
        failed: bool,
        elapsed: Duration,
        unchanged: bool,
    ) -> (&'static str, u64) {
        // Double the delay on consecutive failures, within these bounds.
        const FIRST: u64 = 60;
        const MAX: u64 = 1800;
        // Pace successful turns and use the maximum delay if they keep
        // finishing quickly without progress.
        const PAUSE: u64 = 10;
        const FAST_LIMIT: u16 = 3;
        if failed {
            self.fast_turns = 0;
            self.error_delay = (self.error_delay * 2).clamp(FIRST, MAX);
            return ("retry", self.error_delay);
        }
        self.error_delay = 0;
        self.fast_turns = if elapsed < Self::FAST && unchanged {
            self.fast_turns + 1
        } else {
            0
        };
        if self.fast_turns >= FAST_LIMIT {
            ("stalled", MAX)
        } else {
            ("continuing", PAUSE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(fixture.run_claude("exit 0", 1), (INCOMPLETE, vec![220]));
    }

    #[test]
    fn run_turns_claude_resume() {
        let mut fixture = RunFixture::new();
        let init = format!(
            r#"test "$(cat)" = 'literal $HOME'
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
touch "$AGENTBOX_OUT/DONE""#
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
        assert_eq!(fixture.run_claude("sleep 30", 1), (1, vec![]));
    }

    #[test]
    fn run_turns_login_required() {
        const LOGIN: u8 = 77;
        for body in [
            r#"echo '{"type":"turn.failed","error":{"code":"invalid_api_key"}}'"#,
            "echo 'Not logged in' >&2; exit 1",
        ] {
            let mut output = Vec::new();
            let result =
                RunFixture::new().run_provider(Agent::Claude, &["-p"], body, 3, &mut output);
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
touch "$AGENTBOX_OUT/limited"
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
touch "$AGENTBOX_OUT/limited"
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
touch "$AGENTBOX_OUT/limited"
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
    fn run_turns_stalled_turns() {
        assert_eq!(
            RunFixture::new().run_claude("echo text", 4),
            (INCOMPLETE, vec![10, 10, 1800])
        );
    }

    #[test]
    fn run_turns_progress_update() {
        let body = r#"if test -f "$AGENTBOX_OUT/started"; then touch "$AGENTBOX_OUT/PROGRESS.md"; else touch "$AGENTBOX_OUT/started"; fi"#;
        assert_eq!(
            RunFixture::new().run_claude(body, 4),
            (INCOMPLETE, vec![10, 10, 10])
        );
    }

    #[test]
    fn next_delay_at_stall_boundary() {
        let mut backoff = Backoff::default();
        let short = Backoff::FAST.checked_sub(Duration::from_nanos(1)).unwrap();
        for duration in [short, short, Backoff::FAST, short, short] {
            assert_eq!(
                backoff.next_delay(false, duration, true),
                ("continuing", 10)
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
}
