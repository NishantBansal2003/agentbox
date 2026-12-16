//! Validate run settings and paths.

use super::CommandError;
use crate::config::Config;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox check`.
#[derive(Debug, Args)]
pub struct CheckArgs {
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
}

impl CheckArgs {
    /// Validate run settings and paths.
    ///
    /// # Errors
    ///
    /// Returns an error if the run settings or paths are invalid.
    pub fn execute(&self) -> Result<(), CommandError> {
        Config::load(&self.task_dir)?;
        println!("run configuration is valid");
        Ok(())
    }
}
