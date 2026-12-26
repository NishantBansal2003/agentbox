//! Command-line entry point for agentbox runs.

use crate::commands::{
    CheckArgs, CleanArgs, CommandError, DashboardArgs, ExecArgs, GuestLogoutArgs, GuestSetupArgs,
    HealthArgs, LoginArgs, LogsArgs, ResumeArgs, StartArgs, StopArgs, SuperviseArgs, VmWorkerArgs,
};
use clap::{Parser, Subcommand};
use std::process::ExitCode;

mod agent;
mod commands;
mod config;
mod guest;
mod runner;
mod runs;
#[cfg(test)]
#[path = "../tests/common/scenario.rs"]
mod scenario;
mod vm;

// Clap turns `///` comments into help text, so the parser types and hidden
// commands use `//` comments.

// Package metadata and command parsing common to every invocation.
#[derive(Debug, Parser)]
#[command(
    name = "agentbox",
    version,
    about = "Run coding agents in local Gondolin VMs"
)]
struct Cli {
    // Selected public command or internal worker entry point.
    #[command(subcommand)]
    command: Commands,
}

// The binary handles host commands and the supervisor inside the guest.
#[derive(Debug, Subcommand)]
enum Commands {
    /// Validate run settings and paths.
    Check(CheckArgs),
    /// Run an operator-supplied command inside a Gondolin VM.
    Exec(ExecArgs),
    /// Sign in to the agent subscription.
    Login(LoginArgs),
    /// Start work in a background sandbox.
    Start(StartArgs),
    /// Stop the background sandbox for this task.
    Stop(StopArgs),
    /// Restart the sandbox to continue unfinished work.
    Resume(ResumeArgs),
    /// Diagnose the sandbox and report blockers for a task.
    Health(HealthArgs),
    /// Show captured output from the Agentbox sandbox.
    Logs(LogsArgs),
    /// Show the dashboard for a task directory or all existing Agentbox
    /// sandboxes.
    Dashboard(DashboardArgs),
    /// Sign out and delete private task state while keeping results.
    Clean(CleanArgs),
    #[command(name = guest::LOGOUT, hide = true, disable_help_flag = true)]
    GuestLogout(GuestLogoutArgs),
    #[command(name = guest::SETUP, hide = true, disable_help_flag = true)]
    GuestSetup(GuestSetupArgs),
    // Guest entry point for provider turns and session recovery.
    #[command(name = runner::SUPERVISE_COMMAND, hide = true, disable_help_flag = true)]
    Supervise(SuperviseArgs),
    // Host entry point that owns the detached VM and its locks.
    #[command(name = runs::VM_WORKER_COMMAND, hide = true)]
    VmWorker(VmWorkerArgs),
}

/// Initialize logging and report runtime failures once at the CLI boundary.
///
/// # Panics
///
/// Panics if another global logger was installed before startup.
fn main() -> ExitCode {
    simple_logger::SimpleLogger::new()
        .with_level(log::LevelFilter::Info)
        .env()
        .init()
        .expect("Failed to initialize logger");

    match Cli::parse().command.execute() {
        Ok(status) => status,
        Err(error) => {
            log::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

impl Commands {
    /// Dispatch the command and preserve the supervisor's run status.
    ///
    /// # Errors
    ///
    /// Propagates failures from the selected command.
    fn execute(self) -> Result<ExitCode, CommandError> {
        match self {
            Self::Check(args) => args.execute()?,
            Self::Clean(args) => return args.execute(),
            Self::GuestLogout(args) => args.execute()?,
            Self::Exec(args) => return args.execute().map(ExitCode::from),
            Self::Login(args) => args.execute()?,
            Self::Start(args) => args.execute()?,
            Self::Stop(args) => args.execute()?,
            Self::Resume(args) => args.execute()?,
            Self::Health(args) => args.execute()?,
            Self::Logs(args) => args.execute()?,
            Self::Dashboard(args) => args.execute()?,
            Self::GuestSetup(args) => return args.execute().map(ExitCode::from),
            Self::Supervise(args) => return args.execute().map(ExitCode::from),
            Self::VmWorker(args) => return args.execute().map(ExitCode::from),
        }
        Ok(ExitCode::SUCCESS)
    }
}
