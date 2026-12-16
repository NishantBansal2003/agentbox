//! Live and snapshot run dashboards.

use super::CommandError;
use crate::dashboard::Dashboard;
use clap::Args;
use std::path::PathBuf;

/// Live and snapshot run dashboards.
#[derive(Debug, Args)]
pub struct DashArgs {
    /// Task directory to display. Omit it to show all existing Agentbox
    /// sandboxes.
    task_dir: Option<PathBuf>,
    /// Print an HTML snapshot and exit.
    #[arg(long)]
    once: bool,
}

impl DashArgs {
    /// Serve the dashboard or print a single snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the dashboard cannot be served or printed.
    pub fn execute(&self) -> Result<(), CommandError> {
        let dashboard = Dashboard::new(self.task_dir.as_deref())?;
        if self.once {
            dashboard.print_snapshot()?;
        } else {
            dashboard.serve()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn parse_live_dashboard() {
        for expected in [None, Some("run")] {
            let args = ["agentbox", "dash"].into_iter().chain(expected);
            let Commands::Dash(DashArgs { task_dir, once }) =
                Cli::try_parse_from(args).unwrap().command
            else {
                panic!("dash must select the dashboard");
            };
            assert!(!once);
            assert_eq!(task_dir, expected.map(PathBuf::from));
        }
    }
}
