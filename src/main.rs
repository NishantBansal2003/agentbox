//! Command-line entry point for agentbox runs.

use crate::commands::{
    CheckArgs, CommandError, DashArgs, HealthArgs, LoginArgs, LogsArgs, ResumeArgs, ShellArgs,
    StartArgs, StopArgs, SuperviseArgs,
};
use clap::{Parser, Subcommand};
use std::process::ExitCode;

mod agent;
mod commands;
mod config;
mod dashboard;
mod diagnostics;
mod runner;
mod sandbox;

#[derive(Debug, Parser)]
#[command(
    name = "agentbox",
    version,
    about = "Run coding agents in local Docker containers"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Validate run settings and paths.
    Check(CheckArgs),
    /// Sign in to the agent provider.
    Login(LoginArgs),
    /// Start work in a background sandbox.
    Start(StartArgs),
    /// Stop the background sandbox for this task.
    Stop(StopArgs),
    /// Restart the sandbox to continue unfinished work.
    Resume(ResumeArgs),
    /// Diagnose the sandbox and report blockers for a task.
    Health(HealthArgs),
    /// Print retained run logs.
    Logs(LogsArgs),
    /// Inspect the project in an offline shell.
    Shell(ShellArgs),
    /// Show the local dashboard for one run or all runs.
    Dash(DashArgs),
    #[command(name = "__run", hide = true, disable_help_flag = true)]
    Supervise(SuperviseArgs),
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
            Self::Login(args) => args.execute()?,
            Self::Start(args) => args.execute()?,
            Self::Stop(args) => args.execute()?,
            Self::Resume(args) => args.execute()?,
            Self::Health(args) => args.execute()?,
            Self::Logs(args) => args.execute()?,
            Self::Shell(args) => args.execute()?,
            Self::Dash(args) => args.execute()?,
            Self::Supervise(args) => return args.execute().map(ExitCode::from),
        }
        Ok(ExitCode::SUCCESS)
    }
}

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
