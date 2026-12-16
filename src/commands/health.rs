//! Diagnose a task's sandbox from retained evidence and live resource use.

use super::CommandError;
use crate::diagnostics;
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
    /// Print health evidence for the selected sandbox.
    ///
    /// # Errors
    ///
    /// Returns an error if the sandbox cannot be inspected or the report cannot
    /// be written.
    pub fn execute(&self) -> Result<(), CommandError> {
        Ok(diagnostics::health(
            &self.task_dir,
            self.json,
            io::stdout().lock(),
        )?)
    }
}
