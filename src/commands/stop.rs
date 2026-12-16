//! Stop the background sandbox for a task.

use super::CommandError;
use crate::sandbox::Action;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox stop`.
#[derive(Debug, Args)]
pub struct StopArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
}

impl StopArgs {
    /// Stop the background sandbox for this task.
    ///
    /// # Errors
    ///
    /// Returns an error if container management or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        super::manage(&self.task_dir, Action::Stop)
    }
}
