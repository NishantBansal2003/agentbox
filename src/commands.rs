//! Command arguments and handlers for the Agentbox CLI.

use std::fmt::Display;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};

use crate::config;
use crate::sandbox::{self, Action, Mode};

mod __run;
mod check;
mod dash;
mod login;
mod logs;
mod resume;
mod shell;
mod start;
mod status;
mod stop;

pub use __run::SuperviseArgs;
pub use check::CheckArgs;
pub use dash::DashArgs;
pub use login::LoginArgs;
pub use logs::LogsArgs;
pub use resume::ResumeArgs;
pub use shell::ShellArgs;
pub use start::StartArgs;
pub use status::StatusArgs;
pub use stop::StopArgs;

/// Validate the run before creating a container.
fn run(dir: &Path, mode: Mode) -> ExitCode {
    let config = match config::check(dir) {
        Ok(config) => config,
        Err(error) => return failure(error),
    };
    sandbox::run(dir, &config, mode).map_or_else(failure, exec_docker)
}

/// Manage an existing container even if its manifest has changed.
fn manage(dir: &Path, action: Action) -> ExitCode {
    match sandbox::manage(dir, action) {
        Ok(Some(docker)) => exec_docker(docker),
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => failure(error),
    }
}

/// Replace this process so Docker receives terminal signals directly.
/// Returns only if Docker cannot start.
fn exec_docker(mut docker: Command) -> ExitCode {
    failure(format_args!("cannot start docker: {}", docker.exec()))
}

/// Log a command failure and return its exit status.
fn failure(error: impl Display) -> ExitCode {
    log::error!("{error}");
    ExitCode::FAILURE
}
