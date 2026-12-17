//! Stop the background sandbox for a task.

use super::CommandError;
use crate::sandbox::ContainerInfo;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox stop`.
#[derive(Debug, Args)]
pub struct StopArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
}

impl StopArgs {
    /// Stop the task's container while retaining it for logs or resume.
    ///
    /// # Errors
    ///
    /// Returns an error if lookup fails or Docker cannot start.
    pub fn execute(&self) -> Result<(), CommandError> {
        Ok(ContainerInfo::inspect_task(&self.task_dir)?.stop()?)
    }
}
