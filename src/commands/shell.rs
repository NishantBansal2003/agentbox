//! Offline workspace inspection.

use std::process::ExitCode;

use clap::Args;

use super::JobArgs;
use crate::sandbox::Mode;

/// Offline workspace inspection.
#[derive(Debug, Args)]
pub struct ShellArgs {
    #[command(flatten)]
    job: JobArgs,
    /// Discard edits when the shell exits.
    #[arg(long, conflicts_with = "persist")]
    copy: bool,
    /// Open the agent's saved workspace.
    #[arg(long)]
    persist: bool,
}

impl ShellArgs {
    /// Open the requested workspace in an offline shell.
    pub fn execute(&self) -> ExitCode {
        let mode = if self.copy {
            Mode::Copy
        } else if self.persist {
            Mode::Persist
        } else {
            Mode::ReadOnly
        };
        self.job.run(mode)
    }
}
