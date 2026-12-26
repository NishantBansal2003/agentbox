//! Validate run settings and paths.

use super::CommandError;
use crate::config::Config;
use crate::vm;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox check`.
#[derive(Debug, Args)]
pub struct CheckArgs {
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
}

impl CheckArgs {
    /// Check the manifest and mount paths before launching a VM.
    ///
    /// # Errors
    ///
    /// Returns an error if the run settings or paths are invalid.
    ///
    /// # Panics
    ///
    /// Panics if stdout cannot be written.
    pub fn execute(&self) -> Result<(), CommandError> {
        let config = Config::load(&self.task_dir)?;
        vm::validate_assets(&config.gondolin)?;
        println!("run configuration is valid");
        Ok(())
    }
}
