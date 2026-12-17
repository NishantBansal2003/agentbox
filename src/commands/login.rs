//! Sign in to the agent subscription.

use super::CommandError;
use crate::config::Config;
use crate::sandbox::Sandbox;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox login`.
#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
}

impl LoginArgs {
    /// Sign in to the agent subscription.
    ///
    /// # Errors
    ///
    /// Returns an error if validation, container setup or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        let config = Config::load(&self.task_dir)?;
        Ok(Sandbox::new(config)?.login()?)
    }
}
