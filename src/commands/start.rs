//! Start the agent in the background.

use std::path::PathBuf;

use clap::Args;

use super::CommandError;
use crate::sandbox::Mode;

/// Arguments for `agentbox start`.
#[derive(Debug, Args)]
pub struct StartArgs {
    /// Directory containing run.toml and PROMPT.md.
    run_dir: PathBuf,
}

impl StartArgs {
    /// Start the agent in the background.
    ///
    /// # Errors
    ///
    /// Returns an error if validation, container setup or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        super::run(&self.run_dir, Mode::Start)
    }
}
