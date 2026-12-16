//! Show captured output from the Agentbox sandbox.

use super::CommandError;
use crate::sandbox::Action;
use clap::Args;
use std::path::PathBuf;

/// Arguments for viewing the sandbox output.
#[derive(Debug, Args)]
pub struct LogsArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
    /// Keep streaming output as it arrives.
    #[arg(short, long)]
    follow: bool,
}

impl LogsArgs {
    /// Show captured output from the Agentbox sandbox.
    ///
    /// # Errors
    ///
    /// Returns an error if container management or Docker startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        let action = if self.follow {
            Action::Follow
        } else {
            Action::Logs
        };
        super::manage(&self.task_dir, action)
    }
}
