//! Check an agentbox job or inspect it in a container.

use std::env;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::ExitCode;

mod config;
mod sandbox;

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (command, job, copy) = match args.as_slice() {
        [cmd, job] if cmd == "check" || (cmd == "shell" && job != "--copy") => (cmd, job, false),
        [cmd, flag, job] if cmd == "shell" && flag == "--copy" => (cmd, job, true),
        _ => return usage(),
    };

    let paths = match config::check(Path::new(job)) {
        Ok(_) if command == "check" => {
            println!("job configuration is valid");
            return ExitCode::SUCCESS;
        }
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };

    // Replace this process so Docker receives terminal signals directly.
    match sandbox::shell(&paths, copy) {
        Ok(mut docker) => eprintln!("error: cannot start docker: {}", docker.exec()),
        Err(error) => eprintln!("error: {error}"),
    }
    ExitCode::FAILURE
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: agentbox check <job-directory>\n       agentbox shell [--copy] <job-directory>"
    );
    ExitCode::from(2)
}
