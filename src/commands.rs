//! Command arguments and handlers for the Agentbox CLI.

use crate::config::ConfigError;
use crate::runner::RunnerError;
use crate::vm::GondolinError;

mod check;
mod clean;
mod dashboard;
mod exec;
mod guest_logout;
mod guest_setup;
mod health;
mod login;
mod logs;
mod resume;
mod start;
mod stop;
mod supervise;
mod vm_worker;
pub use check::CheckArgs;
pub use clean::CleanArgs;
pub use dashboard::DashboardArgs;
use dashboard::DashboardError;
pub use exec::ExecArgs;
pub use guest_logout::GuestLogoutArgs;
pub use guest_setup::GuestSetupArgs;
pub use health::HealthArgs;
pub use login::LoginArgs;
pub use logs::LogsArgs;
pub use resume::ResumeArgs;
pub use start::StartArgs;
pub use stop::StopArgs;
pub use supervise::SuperviseArgs;
pub use vm_worker::VmWorkerArgs;

/// Operation errors forwarded with their original messages to the CLI boundary.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// A filesystem operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Cleaning a task failed.
    #[error(transparent)]
    Clean(#[from] clean::CleanError),
    /// Invalid run settings or paths.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The Gondolin command could not be run.
    #[error(transparent)]
    Gondolin(#[from] GondolinError),
    /// Guest setup failed before handing off to the requested program.
    #[error(transparent)]
    Guest(#[from] guest_setup::SetupError),
    /// The recovery supervisor failed.
    #[error(transparent)]
    Runner(#[from] RunnerError),
    /// The dashboard could not be displayed.
    #[error(transparent)]
    Dashboard(#[from] DashboardError),
}
