//! Command-line interface for checking an agentbox job.

use std::env;
use std::path::Path;
use std::process::ExitCode;

mod config;

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [command, job] = args.as_slice() else {
        return usage();
    };
    if command != "check" {
        return usage();
    }

    match config::check(Path::new(job)) {
        Ok(()) => {
            println!("job configuration is valid");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: agentbox check <job-directory>");
    ExitCode::from(2)
}
