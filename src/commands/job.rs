//! Commands that take a single job directory.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use clap::Args;

use super::failure;
use crate::config;
use crate::sandbox::{self, Action, Mode};

/// Commands that take a single job directory.
#[derive(Debug, Args)]
pub struct JobArgs {
    /// Directory containing job.toml and PROMPT.md.
    #[arg(value_name = "JOB_DIRECTORY")]
    dir: PathBuf,
}

impl JobArgs {
    /// Validate a job without launching Docker.
    pub fn check(&self) -> ExitCode {
        if let Err(error) = config::check(&self.dir) {
            return failure(error);
        }
        println!("job configuration is valid");
        ExitCode::SUCCESS
    }

    /// Validate the job before creating a container.
    pub fn run(&self, mode: Mode) -> ExitCode {
        let job = match config::check(&self.dir) {
            Ok(job) => job,
            Err(error) => return failure(error),
        };
        sandbox::run(&self.dir, &job, mode).map_or_else(failure, exec_docker)
    }

    /// Manage an existing container even if its manifest has changed.
    pub fn manage(&self, action: Action) -> ExitCode {
        match sandbox::manage(&self.dir, action) {
            Ok(Some(docker)) => exec_docker(docker),
            Ok(None) => ExitCode::SUCCESS,
            Err(error) => failure(error),
        }
    }
}

/// Replace this process so Docker receives terminal signals directly.
/// Returns only if Docker cannot start.
fn exec_docker(mut docker: Command) -> ExitCode {
    failure(format_args!("cannot start docker: {}", docker.exec()))
}
