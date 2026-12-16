//! Command-line entry point for agentbox jobs.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::commands::{DashArgs, JobArgs, LogsArgs, ShellArgs, SuperviseArgs};
use crate::sandbox::{Action, Mode};

mod commands;
mod config;
mod dashboard;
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
    /// Validate job settings and paths.
    Check(JobArgs),
    /// Sign in to the provider for a hosted job.
    Login(JobArgs),
    /// Start a background job.
    Start(JobArgs),
    /// Stop a running job.
    Stop(JobArgs),
    /// Resume an unfinished job.
    Resume(JobArgs),
    /// Show job state and container ID.
    Status(JobArgs),
    /// Print retained job logs.
    Logs(LogsArgs),
    /// Inspect the project in an offline shell.
    Shell(ShellArgs),
    /// Show the local dashboard for one job or all jobs.
    Dash(DashArgs),
    #[command(name = "__run", hide = true, disable_help_flag = true)]
    Supervise(SuperviseArgs),
}

fn main() -> ExitCode {
    simple_logger::init_with_env().expect("Failed to initialize logger");

    let cli = Cli::parse();
    match cli.command {
        Commands::Check(job) => job.check(),
        Commands::Login(job) => job.run(Mode::Login),
        Commands::Start(job) => job.run(Mode::Start),
        Commands::Stop(job) => job.manage(Action::Stop),
        Commands::Resume(job) => job.manage(Action::Resume),
        Commands::Status(job) => job.manage(Action::Status),
        Commands::Logs(args) => args.execute(),
        Commands::Shell(args) => args.execute(),
        Commands::Dash(args) => args.execute(),
        Commands::Supervise(args) => args.execute(),
    }
}
