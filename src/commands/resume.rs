//! Resume an unfinished run.

use std::path::PathBuf;

use clap::Args;

use super::CommandError;
use crate::sandbox::Action;

/// Arguments for `agentbox resume`.
#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// Directory used to start the run.
    run_dir: PathBuf,
}

impl ResumeArgs {
    /// Resume an unfinished run.
    ///
    /// # Errors
    ///
    /// Returns an error if container management or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        super::manage(&self.run_dir, Action::Resume)
    }
}
