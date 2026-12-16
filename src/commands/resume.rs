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
    /// Restart the sandbox to continue unfinished work.
    ///
    /// # Errors
    ///
    /// Returns an error if container management or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        Ok(ContainerInfo::for_task(&self.task_dir)?.resume()?)
    }
}
