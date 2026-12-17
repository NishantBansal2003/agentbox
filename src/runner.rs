//! Supervise recovery turns inside a run container.

use self::checkpoint::Checkpoint;
use crate::agent::Agent;
use serde_json::json;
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
pub use events::{Outcome, decision};

/// Hidden CLI entry point the sandbox uses to start the supervisor.
pub const SUPERVISE_COMMAND: &str = "__supervise";

/// Failures that prevent the supervisor from returning a task exit status.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// The container did not supply the required supervisor settings.
    #[error("invalid recovery arguments")]
    Arguments,
    /// A run file, provider process or output stream failed.
    #[error("recovery failed: {0}")]
    Io(#[from] io::Error),
}

/// How recovery turns handle a recorded session.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SessionMode {
    /// Start a new conversation on each turn.
    Fresh,
    /// Continue the recorded conversation when available.
    Resume,
}

/// Settings for launching and retrying turns within one container invocation.
struct Runner {
    agent: Agent,
    args: Vec<String>,
    model: Option<String>,
    effort: Option<String>,
    prompt: PathBuf,
    output_dir: PathBuf,
    attempts: NonZeroU16,
    timeout: Duration,
    mode: SessionMode,
    now: fn() -> u64,
}

/// Retry state for consecutive failures or short turns without progress.
#[derive(Default)]
struct Backoff {
    error_delay: u64,
    fast_turns: u16,
}

impl SessionMode {
    /// Encode the session mode for the internal container command.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Resume => "resume",
        }
    }

    /// Read the session mode passed by the container entry point.
    fn parse(value: &str) -> Option<Self> {
        [Self::Fresh, Self::Resume]
            .into_iter()
            .find(|mode| mode.as_str() == value)
    }
}

impl Runner {
    /// Read the supervisor settings from the internal command and container
    /// environment.
    ///
    /// # Errors
    ///
    /// Rejects invalid arguments, missing required environment variables
    /// or an agent home that cannot be created.
    fn from_environment(args: &[OsString]) -> Result<Self, RunnerError> {
        let args = args
            .iter()
            .map(|arg| arg.to_str().ok_or(RunnerError::Arguments))
            .collect::<Result<Vec<_>, _>>()?;
        // The fixed prefix belongs to Agentbox. Forward the remaining flags to
        // the provider when starting a fresh turn.
        let [attempts, timeout, mode, prompt, agent, flags @ ..] = args.as_slice() else {
            return Err(RunnerError::Arguments);
        };
        let agent = Agent::parse(agent).ok_or(RunnerError::Arguments)?;
        let mode = SessionMode::parse(mode).ok_or(RunnerError::Arguments)?;
        let attempts = attempts.parse().map_err(|_| RunnerError::Arguments)?;
        let seconds: NonZeroU32 = timeout.parse().map_err(|_| RunnerError::Arguments)?;
        let output_dir = env::var_os("AGENTBOX_OUT").ok_or(RunnerError::Arguments)?;
        fs::create_dir_all(env::var_os("HOME").ok_or(RunnerError::Arguments)?)?;
        Ok(Self {
            agent,
            args: flags.iter().map(|s| String::from(*s)).collect(),
            model: env::var("AGENTBOX_MODEL")
                .ok()
                .filter(|model| !model.is_empty()),
            effort: env::var("AGENTBOX_EFFORT")
                .ok()
                .filter(|effort| !effort.is_empty()),
            prompt: prompt.into(),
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
    fn run(
        &self,
        launch: impl Fn() -> Command,
        mut sleep: impl FnMut(u64),
        mut output: impl Write,
        mut errors: impl Write + Send,
    ) -> io::Result<u8> {
        let agent = self.agent.name();
        let done = self.output_dir.join("DONE");
        let progress = self.output_dir.join("PROGRESS.md");
        let modified = || progress.metadata().and_then(|m| m.modified()).ok();
        fs::create_dir_all(&self.output_dir)?;
        // Store the checkpoint beside out in the workspace volume. Fresh
        // sessions still honor a saved quota reset.
        let mut state = Checkpoint::load(
            self.output_dir
                .with_file_name(format!(".{agent}-state.json")),
        )?;
        let mut backoff = Backoff::default();
        let mut turn = 1;
        loop {
            if done.is_file() {
                return Ok(0);
            }
            state.wait_for_reset((self.now)(), &mut sleep, &mut output)?;
            let before = modified();
            let start = Instant::now();
            writeln!(
                output,
                "{}",
                json!({"agentbox":"running","turn":turn,"agent":agent})
            )?;
            let mut command = launch();
            command.env("AGENTBOX_OUT", &self.output_dir);
            match (self.mode, state.session()) {
                (SessionMode::Resume, Some(id)) => self.agent.resume(&mut command, id),
                _ => {
                    command.args(&self.args);
                }
            }
            if let Some(model) = &self.model {
                command.arg(format!("--model={model}"));
            }
            if let Some(effort) = &self.effort {
                self.agent.apply_effort(&mut command, effort);
            }
            command.stdin(File::open(&self.prompt)?);
            let outcome = process::invoke(
                &mut command,
                self.timeout,
                self.now,
                &mut output,
                &mut errors,
                |event| state.record_session(events::session(event)),
            )?;
            let last = turn == self.attempts.get();
            let failed = matches!(outcome, Outcome::Failed | Outcome::TimedOut);
            if failed {
                let reason = if outcome == Outcome::TimedOut {
                    "turn_timeout"
                } else {
                    "turn_failed"
                };
                writeln!(output, "{}", json!({"agentbox":reason,"turn":turn}))?;
            }
            match outcome {
                Outcome::Login => {
                    writeln!(output, "{}", json!({"agentbox":"login_required"}))?;
                    return Ok(77);
                }
                Outcome::Limited(until) => {
                    // A quota rejection delays the current turn without
                    // spending a retry.
                    state.set_reset(Some(until))?;
                    continue;
                }
                Outcome::Success if done.is_file() => {
                    writeln!(output, "{}", json!({"agentbox":"done"}))?;
                    return Ok(0);
                }
                Outcome::Success if last => return Ok(75),
                Outcome::Failed | Outcome::TimedOut if last => return Ok(1),
                Outcome::Success | Outcome::Failed | Outcome::TimedOut => {}
            }
            let (phase, delay) = backoff.next(failed, start.elapsed(), before == modified());
            writeln!(
                output,
                "{}",
                json!({"agentbox":phase,"until":(self.now)()+delay})
            )?;
            sleep(delay);
            turn += 1;
        }
    }
}

impl Backoff {
    /// Short turns without a progress update count toward the stall limit.
    const FAST: Duration = Duration::from_secs(120);

    /// Back off after crashes and repeated short turns without progress.
    fn next(&mut self, failed: bool, elapsed: Duration, unchanged: bool) -> (&str, u64) {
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

/// Run the internal container command after workspace initialization.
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
    Ok(runner.run(
        || Command::new(runner.agent.name()),
        |delay| thread::sleep(Duration::from_secs(delay)),
        io::stdout(),
        io::stderr(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;
    use tempfile::TempDir;

    const SESSION: &str = "b0043530-ee60-4cd2-9d06-871d2be1b637";
    const INCOMPLETE: u8 = 75;

    struct Run {
        root: TempDir,
        mode: SessionMode,
        timeout: Duration,
    }

    impl Run {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            fs::write(root.path().join("prompt"), "literal $HOME").unwrap();
            Self {
                root,
                mode: SessionMode::Resume,
                timeout: Duration::from_secs(5),
            }
        }

        fn run(&self, agent: Agent, args: &[&str], body: &str, attempts: u16) -> (u8, Vec<u64>) {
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
                args: args.iter().map(|s| String::from(*s)).collect(),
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
                .run(
                    launch,
                    |delay| {
                        assert!(
                            waits.len() <= usize::from(attempts),
                            "scripted run exceeded its wait budget"
                        );
                        waits.push(delay);
                    },
                    io::sink(),
                    io::sink(),
                )
                .unwrap();
            (code, waits)
        }

        fn claude(&self, body: &str, attempts: u16) -> (u8, Vec<u64>) {
            self.run(Agent::Claude, &["-p"], body, attempts)
        }
    }

    #[test]
    fn run_claude_resume() {
        let mut run = Run::new();
        let init = format!(
            r#"test "$(cat)" = 'literal $HOME'
echo '{{"type":"system","subtype":"init","session_id":"{SESSION}"}}'"#
        );
        assert_eq!(run.claude(&init, 1), (INCOMPLETE, vec![]));
        run.mode = SessionMode::Fresh;
        assert_eq!(run.claude(r#"test "$*" = "-p""#, 1), (INCOMPLETE, vec![]));
        run.mode = SessionMode::Resume;
        let args = Agent::Claude.start_args().join(" ");
        let finish = format!(
            r#"test "$*" = "{args} --resume {SESSION}"
touch "$AGENTBOX_OUT/DONE""#
        );
        assert_eq!(run.claude(&finish, 1), (0, vec![]));
        assert_eq!(run.claude("exit 9", 1), (0, vec![]));
    }

    #[test]
    fn run_codex_resume() {
        let run = Run::new();
        let codex = |body: &str| run.run(Agent::Codex, &["exec", "--json", "-"], body, 1);
        for (kind, id) in [
            ("thread.started", "--help"),
            ("item.completed", SESSION),
            ("thread.started", SESSION),
        ] {
            let event = format!(
                r#"test "$*" = "exec --json -"
echo '{{"type":"{kind}","thread_id":"{id}"}}'"#
            );
            assert_eq!(codex(&event), (INCOMPLETE, vec![]));
        }
        let resumed = format!(
            r#"test "$*" = "exec resume -c forced_login_method=chatgpt -c cli_auth_credentials_store=file --ignore-user-config --skip-git-repo-check --dangerously-bypass-approvals-and-sandbox --json {SESSION} -""#
        );
        assert_eq!(codex(&resumed), (INCOMPLETE, vec![]));
    }

    #[test]
    fn run_error_backoff() {
        assert_eq!(
            Run::new().claude("exit 9", 8),
            (1, vec![60, 120, 240, 480, 960, 1800, 1800])
        );
    }

    #[test]
    fn run_stalled_turns() {
        assert_eq!(
            Run::new().claude("echo text", 4),
            (INCOMPLETE, vec![10, 10, 1800])
        );
    }

    #[test]
    fn run_progress_update() {
        let body = r#"if test -f "$AGENTBOX_OUT/started"; then touch "$AGENTBOX_OUT/PROGRESS.md"; else touch "$AGENTBOX_OUT/started"; fi"#;
        assert_eq!(Run::new().claude(body, 4), (INCOMPLETE, vec![10, 10, 10]));
    }

    #[test]
    fn run_timeout() {
        let mut run = Run::new();
        run.timeout = Duration::from_millis(50);
        assert_eq!(run.claude("sleep 30", 1), (1, vec![]));
    }

    #[test]
    fn run_saved_limit() {
        let run = Run::new();
        let checkpoint = run.root.path().join(".claude-state.json");
        Checkpoint::load(checkpoint)
            .unwrap()
            .set_reset(Some(1220))
            .unwrap();
        assert_eq!(run.claude("exit 0", 1), (INCOMPLETE, vec![220]));
    }

    #[test]
    fn run_login_required() {
        const LOGIN: u8 = 77;
        for body in [
            r#"echo '{"type":"turn.failed","error":{"code":"invalid_api_key"}}'"#,
            "echo 'Not logged in' >&2; exit 1",
        ] {
            assert_eq!(Run::new().claude(body, 3), (LOGIN, vec![]));
        }
    }

    #[test]
    fn run_quota_rejection() {
        let body = r#"if test -f "$AGENTBOX_OUT/limited"; then exit 0; fi
touch "$AGENTBOX_OUT/limited"
echo '{"type":"turn.failed","error":{"code":"usage_limit_reached","resets_at":1300}}'"#;
        assert_eq!(Run::new().claude(body, 1), (INCOMPLETE, vec![420]));
    }

    #[test]
    fn run_error_after_successful_exit() {
        let body = r#"echo '{"type":"result","is_error":true}'"#;
        assert_eq!(Run::new().claude(body, 1), (1, vec![]));
    }

    #[test]
    fn run_transcript_quotes_errors() {
        let body = r#"echo '{"type":"item.completed","text":"invalid API key"}'
echo '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning"}}'
echo '{"type":"result","is_error":false,"result":"usage limit"}'
echo 'too many requests' >&2"#;
        assert_eq!(Run::new().claude(body, 1), (INCOMPLETE, vec![]));
    }

    #[test]
    fn run_reset_boundaries() {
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
                Run::new().claude(&body, 1),
                (INCOMPLETE, vec![wait]),
                "{reset}"
            );
        }
    }

    #[test]
    fn run_reset_diagnostics() {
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
                Run::new().claude(&body, 1),
                (INCOMPLETE, vec![wait]),
                "{message}"
            );
        }
    }

    #[test]
    fn next_stall_boundary() {
        let mut backoff = Backoff::default();
        let short = Backoff::FAST.checked_sub(Duration::from_nanos(1)).unwrap();
        for duration in [short, short, Backoff::FAST, short, short] {
            assert_eq!(backoff.next(false, duration, true), ("continuing", 10));
        }
        assert_eq!(backoff.next(false, short, true), ("stalled", 1800));
    }

    #[test]
    fn run_provider_events() {
        let run = Run::new();
        let body = format!(
            r#"echo '{{"type":"system","subtype":"other","session_id":"{SESSION}"}}'
echo '{{"type":"error","message":"temporary"}}'
echo '{{"type":"turn.completed"}}'"#
        );
        assert_eq!(run.claude(&body, 1), (INCOMPLETE, vec![]));
        assert_eq!(run.claude(r#"test "$#" = 1"#, 1), (INCOMPLETE, vec![]));
    }
}
