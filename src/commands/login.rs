//! Sign in to the provider for a hosted run.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use crate::sandbox::Mode;

/// Arguments for `agentbox login`.
#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Directory containing run.toml and PROMPT.md.
    run_dir: PathBuf,
}

impl LoginArgs {
    /// Sign in to the provider for a hosted run.
    pub fn execute(&self) -> ExitCode {
        super::run(&self.run_dir, Mode::Login)
    }
}
