//! Show run state and container ID.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use crate::sandbox::Action;

/// Arguments for `agentbox status`.
#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Directory used to start the run.
    run_dir: PathBuf,
}

impl StatusArgs {
    /// Show run state and container ID.
    pub fn execute(&self) -> ExitCode {
        super::manage(&self.run_dir, Action::Status)
    }
}
