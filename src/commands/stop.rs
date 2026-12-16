//! Stop an active run.

use super::CommandError;
use crate::sandbox::Action;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox stop`.
#[derive(Debug, Args)]
pub struct StopArgs {
    /// Directory used to start the run.
    run_dir: PathBuf,
}

impl StopArgs {
    /// Stop an active run.
    ///
    /// # Errors
    ///
    /// Returns an error if container management or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        super::manage(&self.run_dir, Action::Stop)
    }
}
