//! Stop an active run.

use std::path::PathBuf;

use clap::Args;

use super::CommandError;
use crate::sandbox::Action;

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
