//! Command arguments and handlers for the Agentbox CLI.

use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use crate::config;
use crate::dashboard::DashboardError;
use crate::runner::RunnerError;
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

/// Runtime failures reported by the CLI.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// Invalid run settings or paths.
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    /// Container setup or management failed.
    #[error(transparent)]
    Sandbox(#[from] sandbox::SandboxError),
    /// The recovery supervisor failed.
    #[error(transparent)]
    Runner(#[from] RunnerError),
    /// The dashboard could not be displayed.
    #[error(transparent)]
    Dashboard(#[from] DashboardError),
    /// Docker could not replace the current process.
    #[error("cannot start docker: {0}")]
    Docker(#[source] io::Error),
}

/// Validate the run before creating a container.
///
/// # Errors
///
/// Returns an error if validation, container setup or Docker startup fails.
fn run(dir: &Path, mode: Mode) -> Result<(), CommandError> {
    let config = config::check(dir)?;
    exec_docker(sandbox::run(dir, &config, mode)?)
}

/// Manage an existing container even if its manifest has changed.
///
/// # Errors
///
/// Returns an error if container management or Docker startup fails.
fn manage(dir: &Path, action: Action) -> Result<(), CommandError> {
    if let Some(docker) = sandbox::manage(dir, action)? {
        return exec_docker(docker);
    }
    Ok(())
}

/// Replace this process so Docker receives terminal signals directly.
///
/// # Errors
///
/// Returns only if Docker cannot start.
fn exec_docker(mut docker: Command) -> Result<(), CommandError> {
    Err(CommandError::Docker(docker.exec()))
}
