//! Start the agent in the background.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use crate::sandbox::Mode;

/// Arguments for `agentbox start`.
#[derive(Debug, Args)]
pub struct StartArgs {
    /// Directory containing run.toml and PROMPT.md.
    run_dir: PathBuf,
}

impl StartArgs {
    /// Start the agent in the background.
    pub fn execute(&self) -> ExitCode {
        super::run(&self.run_dir, Mode::Start)
    }
}
