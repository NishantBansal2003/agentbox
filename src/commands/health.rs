//! Report the status and blockers of a task's run.

use super::CommandError;
use crate::runs::Status;
use clap::Args;
use std::io;
use std::path::PathBuf;

/// Arguments for `agentbox health`.
#[derive(Debug, Args)]
pub struct HealthArgs {
    /// Directory identifying the task.
    task_dir: PathBuf,
    /// Print the health report as JSON.
    #[arg(long)]
    json: bool,
}

impl HealthArgs {
    /// Print the run's phase, activity, retry time and blockers.
    ///
    /// # Errors
    ///
    /// Reports a missing run or unreadable status files.
    pub fn execute(&self) -> Result<(), CommandError> {
        Status::read(&self.task_dir)?.write(self.json, io::stdout().lock())?;
        Ok(())
    }
}
