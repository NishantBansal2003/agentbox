//! Start work in a background sandbox.

use super::CommandError;
use crate::config::Config;
use crate::sandbox::Sandbox;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox start`.
#[derive(Debug, Args)]
pub struct StartArgs {
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
}

impl StartArgs {
    /// Start work in a background sandbox.
    ///
    /// # Errors
    ///
    /// Returns an error if validation, container setup or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        let config = Config::load(&self.task_dir)?;
        Ok(Sandbox::new(config)?.start()?)
    }
}
