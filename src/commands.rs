//! Command arguments and handlers for the Agentbox CLI.

use crate::config::{Config, ConfigError};
use crate::dashboard::DashboardError;
use crate::runner::RunnerError;
use crate::sandbox::{self, Action, ContainerInfo, Mode, Sandbox};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

mod check;
mod dash;
mod health;
mod login;
mod logs;
mod resume;
mod start;
mod stop;
mod supervise;
pub use check::CheckArgs;
pub use dash::DashArgs;
pub use health::HealthArgs;
pub use login::LoginArgs;
pub use logs::LogsArgs;
pub use resume::ResumeArgs;
pub use start::StartArgs;
pub use stop::StopArgs;
pub use supervise::SuperviseArgs;

/// Runtime failures reported by the CLI.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// Invalid run settings or paths.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// Container setup or management failed.
    #[error(transparent)]
    Sandbox(#[from] sandbox::SandboxError),
    /// The recovery supervisor failed.
    #[error(transparent)]
    Runner(#[from] RunnerError),
    /// The dashboard could not be displayed.
    #[error(transparent)]
    Dashboard(#[from] DashboardError),
    /// Sandbox diagnostics could not be collected.
    #[error(transparent)]
    Health(#[from] crate::diagnostics::HealthError),
    /// Docker could not replace the current process.
    #[error("cannot start docker: {0}")]
    Docker(#[source] io::Error),
}

/// Validate the run before creating a container.
///
/// # Errors
///
/// Returns an error if validation, container setup or Docker startup fails.
fn run_in_sandbox(task_dir: &Path, mode: Mode) -> Result<(), CommandError> {
    let sandbox = Sandbox::new(Config::load(task_dir)?)?;
    exec_docker(sandbox.command(mode)?)
}

/// Manage an existing container even if its manifest has changed.
///
/// # Errors
///
/// Returns an error if container management or Docker startup fails.
fn manage(task_dir: &Path, action: Action) -> Result<(), CommandError> {
    exec_docker(ContainerInfo::for_task(task_dir)?.manage(action)?)
}

/// Replace this process so Docker receives terminal signals directly.
///
/// # Errors
///
/// Returns only if Docker cannot start.
fn exec_docker(mut docker: Command) -> Result<(), CommandError> {
    Err(CommandError::Docker(docker.exec()))
}
