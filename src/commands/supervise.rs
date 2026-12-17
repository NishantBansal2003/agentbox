//! Internal entry point for container recovery.

use super::CommandError;
use crate::runner;
use clap::Args;
use std::ffi::OsString;

/// Forward provider flags verbatim to the recovery supervisor.
#[derive(Debug, Args)]
pub struct SuperviseArgs {
    // The runner parses the fixed prefix. Clap leaves provider flags intact.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<OsString>,
}

impl SuperviseArgs {
    /// Return the task status code for the container exit.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid arguments or supervisor failures.
    ///
    /// # Panics
    ///
    /// Panics if a provider worker panics or a piped stream is missing.
    pub fn execute(&self) -> Result<u8, CommandError> {
        Ok(runner::supervise(&self.args)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn parse_provider_flags() {
        let args = [
            "1",
            "5",
            "fresh",
            "/PROMPT.md",
            "codex",
            "exec",
            "--json",
            "--help",
            "-",
        ];
        let input = ["agentbox", "__supervise"].into_iter().chain(args);
        let Commands::Supervise(SuperviseArgs { args: actual }) =
            Cli::try_parse_from(input).unwrap().command
        else {
            panic!("__supervise must select the supervisor");
        };
        assert_eq!(actual, args.map(OsString::from));
    }
}
