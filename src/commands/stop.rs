//! Stop the background sandbox for a task.

use super::{CommandError, exec};
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox stop`.
#[derive(Debug, Args)]
pub struct StopArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
}

impl StopArgs {
    /// Stop the task’s VM while retaining its disk for logs or resume.
    ///
    /// # Errors
    ///
    /// Returns an error if lookup fails or the VM cannot stop.
    pub fn execute(&self) -> Result<(), CommandError> {
        exec::stop(&self.task_dir)
    }
}
