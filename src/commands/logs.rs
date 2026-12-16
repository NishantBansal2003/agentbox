//! Retained and streaming job logs.

use std::process::ExitCode;

use clap::Args;

use super::JobArgs;
use crate::sandbox::Action;

/// Retained and streaming job logs.
#[derive(Debug, Args)]
pub struct LogsArgs {
    #[command(flatten)]
    job: JobArgs,
    /// Stream new output.
    #[arg(short, long)]
    follow: bool,
}

impl LogsArgs {
    /// Show retained output and optionally follow new entries.
    pub fn execute(&self) -> ExitCode {
        self.job.manage(if self.follow {
            Action::Follow
        } else {
            Action::Logs
        })
    }
}
