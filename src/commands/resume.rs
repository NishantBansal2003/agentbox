//! Restart the sandbox to continue unfinished work.

use super::{CommandError, exec};
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox resume`.
#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
}

impl ResumeArgs {
    /// Restart the retained VM with its existing mounts and settings.
    ///
    /// # Errors
    ///
    /// Returns an error if the run is missing, or cannot resume.
    pub fn execute(&self) -> Result<(), CommandError> {
        exec::resume(&self.task_dir)
    }
}
