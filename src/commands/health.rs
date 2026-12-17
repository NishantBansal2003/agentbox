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
    /// Write a text or JSON snapshot of the selected run's health.
    ///
    /// # Errors
    ///
    /// Returns an error if inspection or report output fails.
    ///
    /// # Panics
    ///
    /// Panics if the provider reset timestamp expression is invalid.
    pub fn execute(&self) -> Result<(), CommandError> {
        Ok(diagnostics::health(
            &self.task_dir,
            self.json,
            io::stdout().lock(),
        )?)
    }
}
