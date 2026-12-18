//! Show captured output from the Agentbox sandbox.

use super::{CommandError, exec};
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
    /// Stream the retained VM's logs.
    ///
    /// # Errors
    ///
    /// Returns an error if lookup fails or logs cannot be read.
    pub fn execute(&self) -> Result<(), CommandError> {
        exec::logs(&self.task_dir, self.follow)
    }
}
