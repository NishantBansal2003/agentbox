//! Command-line entry point for agentbox runs.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::commands::{
    CheckArgs, DashArgs, LoginArgs, LogsArgs, ResumeArgs, ShellArgs, StartArgs, StatusArgs,
    StopArgs, SuperviseArgs,
};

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
    /// Validate run settings and paths.
    Check(CheckArgs),
    /// Sign in to the provider for a hosted run.
    Login(LoginArgs),
    /// Start the agent in the background.
    Start(StartArgs),
    /// Stop an active run.
    Stop(StopArgs),
    /// Resume an unfinished run.
    Resume(ResumeArgs),
    /// Show run state and container ID.
    Status(StatusArgs),
    /// Print retained run logs.
    Logs(LogsArgs),
    /// Inspect the project in an offline shell.
    Shell(ShellArgs),
    /// Show the local dashboard for one run or all runs.
    Dash(DashArgs),
    #[command(name = "__run", hide = true, disable_help_flag = true)]
    Supervise(SuperviseArgs),
}

fn main() -> ExitCode {
    simple_logger::init_with_env().expect("Failed to initialize logger");

    let cli = Cli::parse();
    match cli.command {
        Commands::Check(args) => args.execute(),
        Commands::Login(args) => args.execute(),
        Commands::Start(args) => args.execute(),
        Commands::Stop(args) => args.execute(),
        Commands::Resume(args) => args.execute(),
        Commands::Status(args) => args.execute(),
        Commands::Logs(args) => args.execute(),
        Commands::Shell(args) => args.execute(),
        Commands::Dash(args) => args.execute(),
        Commands::Supervise(args) => args.execute(),
    }
}
