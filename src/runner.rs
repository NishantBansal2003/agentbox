//! Supervise agent turns and recovery inside the task VM.

use self::checkpoint::Checkpoint;
use self::events::{Outcome, SupervisorEvent};
use crate::agent::Agent;
use fs_err::{self as fs, File};
use serde::Deserialize;
use std::io::{self, Write};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

mod checkpoint;
pub mod events;
mod process;

/// The supervisor exhausted the turn budget without finishing.
pub const INCOMPLETE: u8 = 75;
/// The agent needs a new subscription sign-in.
pub const LOGIN_REQUIRED: u8 = 77;
/// Hidden CLI entry point the sandbox uses to start the supervisor.
pub const SUPERVISE_COMMAND: &str = "__supervise";
/// File the agent writes in its output directory when the task is finished.
pub const DONE: &str = "DONE";

/// Failures that prevent the supervisor from returning a task exit status.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("missing AGENTBOX_OUT")]
    MissingOutput,
    /// A run file, provider process or output stream failed.
    #[error("recovery failed: {0}")]
    Io(#[from] io::Error),
}

/// The auth method reported by Claude's status command.
#[derive(Deserialize)]
struct AuthStatus {
    #[serde(rename = "authMethod")]
    method: String,
}

/// Settings and clock for one invocation of the guest supervisor.
pub struct Runner {
    /// Provider CLI that runs each turn.
    pub agent: Agent,
    /// Optional provider model override.
    pub model: Option<String>,
    /// Optional provider reasoning effort override.
    pub effort: Option<String>,
    /// Guest prompt file opened as stdin for each turn.
    pub prompt: PathBuf,
    /// Guest path for task artifacts and progress markers.
    pub output_dir: PathBuf,
    /// Turns in a row without a progress update before the supervisor stops.
    pub attempts: NonZeroU16,
    /// Wall-clock limit applied to each provider process group.
    pub timeout: Duration,
    /// Whether the next turn may reuse a saved conversation.
    pub resume_session: bool,
    /// Clock returning Unix seconds for retry and quota deadlines.
    pub now: fn() -> u64,
}

/// Retry state for consecutive failures or short turns without progress.
#[derive(Default)]
struct Backoff {
    /// Delay in seconds after the most recent consecutive failed turn.
    error_delay: u64,
    /// Consecutive short successful turns without a progress update.
    fast_turns: u16,
}

impl Runner {
    /// Run the guest supervisor after workspace initialization.
    pub fn supervise(&self) -> Result<u8, RunnerError> {
        if self.done() {
            return Ok(0);
        }
        if matches!(self.agent, Agent::Claude) && !claude_signed_in() {
            return Ok(login_required(io::stdout().lock())?);
        }
        Ok(self.run_turns(
            || self.agent.command(),
            |delay| thread::sleep(Duration::from_secs(delay)),
            io::stdout(),
            io::stderr(),
        )?)
    }

    /// Run turns until DONE, a login failure or `attempts` turns in a row
    /// without a PROGRESS.md update.
    /// Panics if a provider worker panics or a piped stream is missing.
    fn run_turns(
        &self,
        launch: impl Fn() -> Command,
        mut sleep: impl FnMut(u64),
        mut output: impl Write,
        mut errors: impl Write + Send,
    ) -> io::Result<u8> {
        let provider_name = self.agent.name();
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
            if self.done() {
                return Ok(0);
            }
            checkpoint.wait_for_reset((self.now)(), &mut sleep, &mut output)?;
            if self.done() {
                return Ok(0);
            }
            let progress_before_turn = progress_modified_at();
            let turn_started_at = Instant::now();
            SupervisorEvent::Running {
                agent: self.agent,
                turn,
                turns: self.attempts.get(),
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
                if outcome == Outcome::TimedOut {
                    SupervisorEvent::TurnTimeout { turn }
                } else {
                    SupervisorEvent::TurnFailed { turn }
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
                Outcome::Success if self.done() => {
                    SupervisorEvent::Done.write(&mut output)?;
                    return Ok(0);
                }
                Outcome::Success if last => return Ok(INCOMPLETE),
                Outcome::Failed | Outcome::TimedOut if last => return Ok(1),
                Outcome::Success | Outcome::Failed | Outcome::TimedOut => {}
            }
            let (event, delay) =
                backoff.next_delay(failed, turn_started_at.elapsed(), !progressed, (self.now)());
            event.write(&mut output)?;
            sleep(delay);
            turn = if progressed { 1 } else { turn + 1 };
        }
    }

    /// Only a regular DONE file counts, just as on the host.
    fn done(&self) -> bool {
        self.output_dir
            .join(DONE)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    }

    /// Apply session, provider and prompt settings to the next turn.
    fn configure_turn_command(
        &self,
        mut provider_command: Command,
        checkpoint: &Checkpoint,
    ) -> io::Result<Command> {
        provider_command.env("AGENTBOX_OUT", &self.output_dir);
        self.agent.apply_environment_note(&mut provider_command);
        if self.resume_session
            && let Some(session_id) = checkpoint.session_id()
        {
            self.agent.resume(&mut provider_command, session_id);
        } else {
            provider_command.args(self.agent.start_args());
        }
        if let Some(model) = &self.model {
            provider_command.arg(format!("--model={model}"));
        }
        if let Some(effort) = &self.effort {
            self.agent.apply_effort(&mut provider_command, effort);
        }
        provider_command.stdin(File::open(&self.prompt)?.into_file());
        Ok(provider_command)
    }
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
    serde_json::from_slice::<AuthStatus>(&report).is_ok_and(|status| status.method == "claude.ai")
}

/// Report an expired subscription. Fails if the event cannot be written.
fn login_required(output: impl Write) -> io::Result<u8> {
    SupervisorEvent::LoginRequired.write(output)?;
    Ok(LOGIN_REQUIRED)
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
        now: u64,
    ) -> (SupervisorEvent, u64) {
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
            return (
                SupervisorEvent::Retry {
                    until: now + self.error_delay,
                },
                self.error_delay,
            );
        }
        self.error_delay = 0;
        self.fast_turns = if elapsed < Self::FAST && unchanged {
            self.fast_turns + 1
        } else {
            0
        };
        if self.fast_turns >= FAST_LIMIT {
            (SupervisorEvent::Stalled { until: now + MAX }, MAX)
        } else {
            (SupervisorEvent::Continuing { until: now + PAUSE }, PAUSE)
        }
    }
}

#[cfg(test)]
mod tests;
