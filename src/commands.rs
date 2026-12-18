//! Command arguments and handlers for the Agentbox CLI.

use crate::config::ConfigError;
use crate::runner::RunnerError;
use crate::sandbox::SandboxError;

mod check;
mod check_auth;
mod dashboard;
mod exec;
mod health;
mod login;
mod logs;
mod resume;
mod start;
mod stop;
mod supervise;
pub use check::CheckArgs;
pub use check_auth::{CHECK_AUTH_COMMAND, CheckAuthArgs};
pub use dashboard::DashboardArgs;
use dashboard::DashboardError;
pub use exec::{ExecArgs, VmWorkerArgs};
pub use health::HealthArgs;
pub use login::LoginArgs;
pub use logs::LogsArgs;
pub use resume::ResumeArgs;
pub use start::StartArgs;
pub use stop::StopArgs;
pub use supervise::SuperviseArgs;

/// Operation errors forwarded with their original messages to the CLI boundary.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// Invalid run settings or paths.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// A directory selected for sharing failed guest input validation.
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    /// The Gondolin command could not be run.
    #[error(transparent)]
    Gondolin(#[from] exec::GondolinError),
    /// The recovery supervisor failed.
    #[error(transparent)]
    Runner(#[from] RunnerError),
    /// The dashboard could not be displayed.
    #[error(transparent)]
    Dashboard(#[from] DashboardError),
}
