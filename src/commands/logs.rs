//! Show the output a task's VM has written.

use super::CommandError;
use crate::runs::{POLL, RunState};
use crate::vm::GondolinError;
use clap::Args;
use std::io::{self, Write};
use std::path::PathBuf;
use std::thread;

/// Arguments for `agentbox logs`.
#[derive(Debug, Args)]
pub struct LogsArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
    /// Keep streaming output as it arrives.
    #[arg(short, long)]
    follow: bool,
}

impl LogsArgs {
    /// Stream the retained log, waiting for a running worker with `--follow`.
    ///
    /// # Errors
    ///
    /// Reports a missing run or input/output failures.
    pub fn execute(&self) -> Result<(), CommandError> {
        let state = RunState::of_task(&self.task_dir)?;
        let mut log = state.open_log()?;
        let mut output = io::stdout().lock();
        loop {
            io::copy(&mut log, &mut output).map_err(GondolinError::State)?;
            output.flush().map_err(GondolinError::State)?;
            if !self.follow || !state.active()? {
                // The worker may have written between EOF and lock release.
                io::copy(&mut log, &mut output).map_err(GondolinError::State)?;
                return Ok(());
            }
            thread::sleep(POLL);
        }
    }
}
