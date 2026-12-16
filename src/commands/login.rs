//! Sign in to the provider for a hosted run.

use super::CommandError;
use crate::sandbox::Mode;
use clap::Args;
use std::path::PathBuf;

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
