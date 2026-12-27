//! Internal entry point for recovery in the task VM.

use super::CommandError;
use crate::agent::Agent;
use crate::runner;
use clap::Args;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::PathBuf;

/// Recovery settings supplied by the guest entry point.
#[derive(Debug, Args)]
pub struct SuperviseArgs {
    /// Consecutive turns allowed without progress.
    pub attempts: NonZeroU16,
    /// Wall-clock limit for each turn.
    pub timeout_seconds: NonZeroU32,
    /// Task prompt on the control share.
    pub prompt: PathBuf,
    /// Provider to run.
    pub agent: Agent,
    /// Continue the recorded conversation when available.
    #[arg(long)]
    pub resume_session: bool,
}

impl SuperviseArgs {
    /// Return the task status code to the host bridge.
    ///
    /// # Errors
    ///
    /// Returns an error for missing output settings or supervisor failures.
    ///
    /// # Panics
    ///
    /// Panics if a provider worker panics or a piped stream is missing.
    pub fn execute(self) -> Result<u8, CommandError> {
        Ok(runner::supervise(self)?)
    }
}
