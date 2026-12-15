//! Check an agentbox job or inspect it in a container.

use std::env;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::ExitCode;

use crate::sandbox::Mode;

mod config;
mod sandbox;

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (job, mode) = match args.as_slice() {
        [cmd, job] if cmd == "check" => (job, None),
        [cmd, job] if cmd == "shell" && !job.as_encoded_bytes().starts_with(b"--") => {
            (job, Some(Mode::ReadOnly))
        }
        [cmd, flag, job] if cmd == "shell" => match flag.to_str() {
            Some("--copy") => (job, Some(Mode::Copy)),
            Some("--persist") => (job, Some(Mode::Persist(Path::new(job)))),
            _ => return usage(),
        },
        _ => return usage(),
    };

    let paths = match config::check(Path::new(job)) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };

    let Some(mode) = mode else {
        println!("job configuration is valid");
        return ExitCode::SUCCESS;
    };

    // Replace this process so Docker receives terminal signals directly.
    match sandbox::shell(&paths, mode) {
        Ok(mut docker) => eprintln!("error: cannot start docker: {}", docker.exec()),
        Err(error) => eprintln!("error: {error}"),
    }
    ExitCode::FAILURE
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: agentbox check <job-directory>\n       agentbox shell [--copy|--persist] <job-directory>"
    );
    ExitCode::from(2)
}
