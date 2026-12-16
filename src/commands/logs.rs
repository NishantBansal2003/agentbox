//! Retained and streaming run logs.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use crate::sandbox::Action;

/// Retained and streaming run logs.
#[derive(Debug, Args)]
pub struct LogsArgs {
    /// Directory used to start the run.
    run_dir: PathBuf,
    /// Stream new output.
    #[arg(short, long)]
    follow: bool,
}

impl LogsArgs {
    /// Show retained output and optionally follow new entries.
    pub fn execute(&self) -> ExitCode {
        let action = if self.follow {
            Action::Follow
        } else {
            Action::Logs
        };
        super::manage(&self.run_dir, action)
    }
}
