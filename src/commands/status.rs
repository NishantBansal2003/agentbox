//! Show run state and container ID.

use std::path::PathBuf;

use clap::Args;

use super::CommandError;
use crate::sandbox::Action;

/// Arguments for `agentbox status`.
#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Directory used to start the run.
    run_dir: PathBuf,
}

impl StatusArgs {
    /// Show run state and container ID.
    ///
    /// # Errors
    ///
    /// Returns an error if container management or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        super::manage(&self.run_dir, Action::Status)
    }
}
