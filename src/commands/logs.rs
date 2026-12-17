//! Show captured output from the Agentbox sandbox.

use super::CommandError;
use crate::sandbox::ContainerInfo;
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
    /// Stream the retained container's logs through Docker.
    ///
    /// # Errors
    ///
    /// Returns an error if lookup fails or Docker cannot start.
    pub fn execute(&self) -> Result<(), CommandError> {
        Ok(ContainerInfo::inspect_task(&self.task_dir)?.logs(self.follow)?)
    }
}
