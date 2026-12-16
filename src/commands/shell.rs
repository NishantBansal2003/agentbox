//! Offline workspace inspection.

use std::path::PathBuf;

use clap::Args;

use super::CommandError;
use crate::sandbox::Mode;

/// Offline workspace inspection.
#[derive(Debug, Args)]
pub struct ShellArgs {
    /// Directory containing run.toml and PROMPT.md.
    run_dir: PathBuf,
    /// Discard edits when the shell exits.
    #[arg(long, conflicts_with = "persist")]
    copy: bool,
    /// Open the agent's saved workspace.
    #[arg(long)]
    persist: bool,
}

impl ShellArgs {
    /// Open the requested workspace in an offline shell.
    ///
    /// # Errors
    ///
    /// Returns an error if validation, container setup or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        let mode = if self.copy {
            Mode::Copy
        } else if self.persist {
            Mode::Persist
        } else {
            Mode::ReadOnly
        };
        super::run(&self.run_dir, mode)
    }
}
