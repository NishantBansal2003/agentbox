//! Supervise agent turns and recovery inside the task VM.

use self::checkpoint::Checkpoint;
use crate::agent::Agent;
use serde::Deserialize;
use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::num::{NonZeroU16, NonZeroU32};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

mod checkpoint;
mod events;
mod process;
pub use events::{EventKind, LogEvent, Outcome, SupervisorEvent};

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

/// The auth method reported by Claude's status command.
/// An untagged struct variant rejects positional arrays such as
/// `["claude.ai"]`, which a plain Serde struct would accept.
#[derive(Deserialize)]
#[serde(untagged)]
enum AuthStatus {
    /// JSON object printed by Claude's auth status command.
    Report {
        /// Provider authentication method. Subscription sign-in uses claude.ai.
        #[serde(rename = "authMethod")]
        method: String,
    },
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
    /// Turns in a row without a progress update before the supervisor stops.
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
    let home = env::var_os("HOME").ok_or(RunnerError::Arguments)?;
    if runner.output_dir.join(DONE).is_file() {
        return Ok(0);
    }
    if matches!(runner.agent, Agent::Claude) && !claude_signed_in() {
        return Ok(login_required(io::stdout().lock())?);
    }
    fs::create_dir_all(home)?;
    Ok(runner.run_turns(
        || runner.agent.command(),
        |delay| thread::sleep(Duration::from_secs(delay)),
        io::stdout(),
        io::stderr(),
    )?)
}

/// The subscription report decides login even if Claude exits nonzero.
/// Run outside the project so local configuration cannot affect sign-in.
fn claude_signed_in() -> bool {
    let result = Agent::Claude
        .command()
        .args(["auth", "status", "--json"])
        .current_dir("/tmp")
        .env("PWD", "/tmp")
        .stderr(Stdio::inherit())
        .output();
    let report = match result {
        Ok(output) => output.stdout,
        Err(error) => {
            log::warn!("cannot run claude auth status: {error}");
            return false;
        }
    };
    serde_json::from_slice::<AuthStatus>(&report)
        .is_ok_and(|AuthStatus::Report { method }| method == "claude.ai")
}

/// Report an expired subscription. Fails if the event cannot be written.
fn login_required(output: impl Write) -> io::Result<u8> {
    SupervisorEvent {
        agentbox: "login_required",
        ..SupervisorEvent::default()
    }
    .write(output)?;
    Ok(77)
}

impl Runner {
    /// Read the supervisor settings from the internal command and guest
    /// environment.
    ///
    /// # Errors
    ///
    /// Rejects invalid arguments or a missing output directory setting.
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
        let nonempty_env = |key: &str| env::var(key).ok().filter(|value| !value.is_empty());
        Ok(Self {
            agent,
            args: provider_flags
                .iter()
                .map(|flag| String::from(*flag))
                .collect(),
            model: nonempty_env("AGENTBOX_MODEL"),
            effort: nonempty_env("AGENTBOX_EFFORT"),
            prompt: prompt_path.into(),
            output_dir: output_dir.into(),
            attempts,
            timeout: Duration::from_secs(seconds.get().into()),
            mode,
            now: || UNIX_EPOCH.elapsed().unwrap_or_default().as_secs(),
        })
    }

    /// Run turns until DONE, a login failure or `attempts` turns in a row
    /// without a PROGRESS.md update.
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
                turns: Some(self.attempts.get()),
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
            // A turn that updates PROGRESS.md restores the turn budget, so
            // only turns in a row without progress can stop the run.
            let progressed = progress_before_turn != progress_modified_at();
            let last = !progressed && turn == self.attempts.get();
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
                Outcome::Login => return login_required(&mut output),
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
            let (phase, delay) = backoff.next_delay(failed, turn_started_at.elapsed(), !progressed);
            SupervisorEvent {
                agentbox: phase,
                until: Some((self.now)() + delay),
                ..SupervisorEvent::default()
            }
            .write(&mut output)?;
            sleep(delay);
            turn = if progressed { 1 } else { turn + 1 };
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
            // A failed turn that updated PROGRESS.md starts a new series of
            // failures.
            let previous = if unchanged { self.error_delay } else { 0 };
            self.error_delay = (previous * 2).clamp(FIRST, MAX);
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
mod tests;
