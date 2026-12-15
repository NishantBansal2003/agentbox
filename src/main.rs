//! Command-line entry point for agentbox jobs.

use std::env;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};

use crate::sandbox::Mode;

mod config;
mod dashboard;
mod sandbox;

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [cmd, rest @ ..] = args.as_slice()
        && cmd == "dash"
    {
        let Some((once, dir)) = dashboard_args(rest) else {
            return usage();
        };
        return match dashboard::serve(dir, once) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let [command, options @ .., job] = args.as_slice() else {
        return usage();
    };
    if job.as_encoded_bytes().starts_with(b"--") {
        return usage();
    }
    let dir = Path::new(job);
    let mode = match (command.to_str(), options) {
        (Some(action @ ("stop" | "resume" | "status" | "logs")), []) => {
            return execute(sandbox::manage(dir, action));
        }
        (Some("logs"), [flag]) if flag == "-f" || flag == "--follow" => {
            return execute(sandbox::manage(dir, "follow"));
        }
        (Some("check"), []) => None,
        (Some("login"), []) => Some(Mode::Login(dir)),
        (Some("start"), []) => Some(Mode::Start(dir)),
        (Some("shell"), []) => Some(Mode::ReadOnly),
        (Some("shell"), [flag]) if flag == "--copy" => Some(Mode::Copy),
        (Some("shell"), [flag]) if flag == "--persist" => Some(Mode::Persist(dir)),
        _ => return usage(),
    };
    match config::check(dir) {
        Ok(job) => {
            if let Some(mode) = mode {
                execute(sandbox::run(&job, mode).map(Some))
            } else {
                println!("job configuration is valid");
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn execute(result: Result<Option<Command>, sandbox::Error>) -> ExitCode {
    // Replace this process so Docker receives terminal signals directly.
    match result {
        Ok(None) => return ExitCode::SUCCESS,
        Ok(Some(mut docker)) => eprintln!("error: cannot start docker: {}", docker.exec()),
        Err(error) => eprintln!("error: {error}"),
    }
    ExitCode::FAILURE
}

fn dashboard_args(args: &[std::ffi::OsString]) -> Option<(bool, Option<&Path>)> {
    let (once, rest) = match args {
        [flag, rest @ ..] if flag == "--once" => (true, rest),
        _ => (false, args),
    };
    match rest {
        [] => Some((once, None)),
        [job] if !job.as_encoded_bytes().starts_with(b"--") => Some((once, Some(Path::new(job)))),
        _ => None,
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: agentbox <check|login|start|stop|resume|status> <job-directory>\n       agentbox dash [--once] [job-directory]\n       agentbox logs [-f|--follow] <job-directory>\n       agentbox shell [--copy|--persist] <job-directory>"
    );
    ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_args_live_views() {
        // Both live views must work without starting a server during argument parsing.
        assert_eq!(dashboard_args(&[]), Some((false, None)));
        assert_eq!(
            dashboard_args(&["job".into()]),
            Some((false, Some(Path::new("job"))))
        );
    }
}
