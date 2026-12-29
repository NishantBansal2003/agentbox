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
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Clean(#[from] clean::CleanError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Gondolin(#[from] GondolinError),
    #[error(transparent)]
    Guest(#[from] guest_setup::SetupError),
    #[error(transparent)]
    Runner(#[from] RunnerError),
    #[error(transparent)]
    Dashboard(#[from] DashboardError),
}

/// Quote the canonical path for the operator, including non-printable bytes.
fn quote(path: &std::path::Path) -> String {
    if let Some(s) = path.to_str().filter(|s| !s.contains(char::is_control)) {
        return format!("'{}'", s.replace('\'', "'\"'\"'"));
    }
    format!("$'{}'", path.as_os_str().as_encoded_bytes().escape_ascii())
}
