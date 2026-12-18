//! Validate run settings and paths.

use super::{CommandError, exec};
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
        let assets = config.gondolin.as_ref().ok_or_else(|| {
            exec::GondolinError::Lifecycle("set [gondolin] sdk and image in run.toml".into())
        })?;
        exec::validate_assets(assets)?;
        println!("run configuration is valid");
        Ok(())
    }
}
