//! Command arguments and handlers for the Agentbox CLI.

use crate::config::ConfigError;
use crate::dashboard::DashboardError;
use crate::runner::RunnerError;
use crate::sandbox::SandboxError;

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
    Sandbox(#[from] SandboxError),
    /// The recovery supervisor failed.
    #[error(transparent)]
    Runner(#[from] RunnerError),
    /// The dashboard could not be displayed.
    #[error(transparent)]
    Dashboard(#[from] DashboardError),
    /// Sandbox diagnostics could not be collected.
    #[error(transparent)]
    Health(#[from] crate::diagnostics::HealthError),
}
