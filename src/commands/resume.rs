//! Restart the sandbox to continue unfinished work.

use super::CommandError;
use crate::sandbox::ContainerInfo;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox resume`.
#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
}

impl ResumeArgs {
    /// Restart the retained container with its existing mounts and settings.
    ///
    /// # Errors
    ///
    /// Returns an error if the run is missing, cannot resume or Docker fails
    /// to start.
    pub fn execute(&self) -> Result<(), CommandError> {
        Ok(ContainerInfo::inspect_task(&self.task_dir)?.resume()?)
    }
}
