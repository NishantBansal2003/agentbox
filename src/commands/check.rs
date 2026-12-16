//! Validate run settings and paths.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use super::failure;
use crate::config;

/// Arguments for `agentbox check`.
#[derive(Debug, Args)]
pub struct CheckArgs {
    /// Directory containing run.toml and PROMPT.md.
    run_dir: PathBuf,
}

impl CheckArgs {
    /// Validate run settings and paths.
    pub fn execute(&self) -> ExitCode {
        if let Err(error) = config::check(&self.run_dir) {
            return failure(error);
        }
        println!("run configuration is valid");
        ExitCode::SUCCESS
    }
}
