//! Stop an active run.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use crate::sandbox::Action;

/// Arguments for `agentbox stop`.
#[derive(Debug, Args)]
pub struct StopArgs {
    /// Directory used to start the run.
    run_dir: PathBuf,
}

impl StopArgs {
    /// Stop an active run.
    pub fn execute(&self) -> ExitCode {
        super::manage(&self.run_dir, Action::Stop)
    }
}
