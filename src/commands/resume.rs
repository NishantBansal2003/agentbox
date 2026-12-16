//! Restart the sandbox to continue unfinished work.

use super::CommandError;
use crate::sandbox::Action;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox resume`.
#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// Directory used to start the run.
    run_dir: PathBuf,
}

impl ResumeArgs {
    /// Restart the sandbox to continue unfinished work.
    ///
    /// # Errors
    ///
    /// Returns an error if container management or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        super::manage(&self.run_dir, Action::Resume)
    }
}
