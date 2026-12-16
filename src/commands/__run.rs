//! Internal entry point for container recovery.

use std::ffi::OsString;

use clap::Args;

use super::CommandError;
use crate::runner;

/// Forward provider flags verbatim to the recovery supervisor.
#[derive(Debug, Args)]
pub struct SuperviseArgs {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<OsString>,
}

impl SuperviseArgs {
    /// Preserve the supervisor's run status on exit.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid arguments or supervisor failures.
    pub fn execute(&self) -> Result<u8, CommandError> {
        Ok(runner::supervise(&self.args)?)
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::{Cli, Commands};

    #[test]
    fn parse_provider_flags() {
        // The provider owns all flags after the internal command.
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
        let input = ["agentbox", "__run"].into_iter().chain(args);
        let Commands::Supervise(SuperviseArgs { args: actual }) =
            Cli::try_parse_from(input).unwrap().command
        else {
            panic!("__run must select the supervisor");
        };
        assert_eq!(actual, args.map(OsString::from));
    }
}
