//! Resume an unfinished run.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use crate::sandbox::Action;

/// Arguments for `agentbox resume`.
#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// Directory used to start the run.
    run_dir: PathBuf,
}

impl ResumeArgs {
    /// Resume an unfinished run.
    pub fn execute(&self) -> ExitCode {
        super::manage(&self.run_dir, Action::Resume)
    }
}
