//! Sign in to the provider for a hosted run.

use std::path::PathBuf;

use clap::Args;

use super::CommandError;
use crate::sandbox::Mode;

/// Arguments for `agentbox login`.
#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Directory containing run.toml and PROMPT.md.
    run_dir: PathBuf,
}

impl LoginArgs {
    /// Sign in to the provider for a hosted run.
    ///
    /// # Errors
    ///
    /// Returns an error if validation, container setup or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        super::run(&self.run_dir, Mode::Login)
    }
}
