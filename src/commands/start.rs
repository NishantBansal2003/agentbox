//! Start work in a background sandbox.

use super::{CommandError, exec};
use crate::config::Config;
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox start`.
#[derive(Debug, Args)]
pub struct StartArgs {
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
}

impl StartArgs {
    /// Validate the task, prepare its workspace mounts and launch Gondolin.
    ///
    /// # Errors
    ///
    /// Returns an error if validation, VM setup or worker startup fails.
    ///
    /// # Panics
    ///
    /// Panics if a validated host workspace has no project directory.
    pub fn execute(&self) -> Result<(), CommandError> {
        let config = Config::load(&self.task_dir)?;
        exec::start(&config)
    }
}
