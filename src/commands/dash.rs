//! Live and snapshot run dashboards.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use super::failure;
use crate::dashboard;

/// Live and snapshot run dashboards.
#[derive(Debug, Args)]
pub struct DashArgs {
    /// Directory of the run to display.
    run_dir: Option<PathBuf>,
    /// Print an HTML snapshot and exit.
    #[arg(long)]
    once: bool,
}

impl DashArgs {
    /// Serve the dashboard or print a single snapshot.
    pub fn execute(&self) -> ExitCode {
        dashboard::serve(self.run_dir.as_deref(), self.once)
            .map_or_else(failure, |()| ExitCode::SUCCESS)
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::{Cli, Commands};

    #[test]
    fn parse_live_dashboard() {
        // Check both live views without opening a listener.
        for expected in [None, Some("run")] {
            let args = ["agentbox", "dash"].into_iter().chain(expected);
            let Commands::Dash(DashArgs { run_dir, once }) =
                Cli::try_parse_from(args).unwrap().command
            else {
                panic!("dash must select the dashboard");
            };
            assert!(!once);
            assert_eq!(run_dir, expected.map(PathBuf::from));
        }
    }
}
