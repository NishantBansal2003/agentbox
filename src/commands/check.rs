//! Validate run settings and paths.

use std::path::PathBuf;

use clap::Args;

use super::CommandError;
use crate::config;

/// Arguments for `agentbox check`.
#[derive(Debug, Args)]
pub struct CheckArgs {
    /// Directory containing run.toml and PROMPT.md.
    run_dir: PathBuf,
}

impl CheckArgs {
    /// Validate run settings and paths.
    ///
    /// # Errors
    ///
    /// Returns an error if the run settings or paths are invalid.
    pub fn execute(&self) -> Result<(), CommandError> {
        config::check(&self.run_dir)?;
        println!("run configuration is valid");
        Ok(())
    }
}
