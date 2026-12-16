//! Command-line entry point for agentbox jobs.

use std::process::ExitCode;

use clap::Parser;

use crate::commands::{DashArgs, JobArgs, LogsArgs, ShellArgs, SuperviseArgs};
use crate::sandbox::{Action, Mode};

mod commands;
mod config;
mod dashboard;
mod runner;
mod sandbox;

/// Run coding agents in local Docker containers.
#[derive(Debug, Parser)]
#[command(disable_help_subcommand = true)]
enum Cli {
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
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) if error.use_stderr() => return usage(),
        Err(help) => help.exit(),
    };
    match cli {
        Cli::Check(job) => job.check(),
        Cli::Login(job) => job.run(Mode::Login),
        Cli::Start(job) => job.run(Mode::Start),
        Cli::Stop(job) => job.manage(Action::Stop),
        Cli::Resume(job) => job.manage(Action::Resume),
        Cli::Status(job) => job.manage(Action::Status),
        Cli::Logs(args) => args.execute(),
        Cli::Shell(args) => args.execute(),
        Cli::Dash(args) => args.execute(),
        Cli::Supervise(args) => args.execute(),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: agentbox <check|login|start|stop|resume|status> <job-directory>\n       agentbox dash [--once] [job-directory]\n       agentbox logs [-f|--follow] <job-directory>\n       agentbox shell [--copy|--persist] <job-directory>"
    );
    ExitCode::from(2)
}
