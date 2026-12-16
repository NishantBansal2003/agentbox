//! Command arguments and handlers for the Agentbox CLI.

use std::fmt::Display;
use std::process::ExitCode;

mod dash;
mod job;
mod logs;
mod shell;
mod supervise;

pub use dash::DashArgs;
pub use job::JobArgs;
pub use logs::LogsArgs;
pub use shell::ShellArgs;
pub use supervise::SuperviseArgs;

/// Log a command failure and return its exit status.
fn failure(error: impl Display) -> ExitCode {
    log::error!("{error}");
    ExitCode::FAILURE
}
