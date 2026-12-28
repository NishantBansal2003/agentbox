//! Internal entry point for recovery in the task VM.

use super::CommandError;
use crate::agent::Agent;
use crate::runner::{Runner, RunnerError};
use clap::Args;
use std::env;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

/// Recovery settings supplied by the guest entry point.
#[derive(Debug, Args)]
pub struct SuperviseArgs {
    /// Consecutive turns allowed without progress.
    attempts: NonZeroU16,
    /// Wall-clock limit for each turn.
    timeout_seconds: NonZeroU32,
    /// Task prompt on the control share.
    prompt: PathBuf,
    /// Provider to run.
    agent: Agent,
    /// Continue the recorded conversation when available.
    #[arg(long)]
    resume_session: bool,
}

impl SuperviseArgs {
    /// Return the task status code to the host bridge.
    pub fn execute(self) -> Result<u8, CommandError> {
        let runner = Runner {
            agent: self.agent,
            prompt: self.prompt,
            attempts: self.attempts,
            timeout: Duration::from_secs(self.timeout_seconds.get().into()),
            resume_session: self.resume_session,
            model: env::var("AGENTBOX_MODEL").ok(),
            effort: env::var("AGENTBOX_EFFORT").ok(),
            output_dir: env::var_os("AGENTBOX_OUT")
                .ok_or(RunnerError::MissingOutput)?
                .into(),
            now: || UNIX_EPOCH.elapsed().unwrap_or_default().as_secs(),
        };
        Ok(runner.supervise()?)
    }
}
