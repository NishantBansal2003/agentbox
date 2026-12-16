//! Start work in a background sandbox.

use super::CommandError;
use crate::sandbox::Mode;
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
        super::run_in_sandbox(&self.task_dir, Mode::Start)
    }
}
