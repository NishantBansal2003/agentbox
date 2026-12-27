//! Show the output a task's VM has written.

use super::CommandError;
use crate::runs::{POLL, RunState};
use crate::vm::GondolinError;
use clap::Args;
use std::io::{self, Write};
use std::path::PathBuf;
use std::thread;

/// Arguments for `agentbox logs`.
#[derive(Debug, Args)]
pub struct LogsArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
    /// Keep streaming output as it arrives.
    #[arg(short, long)]
    follow: bool,
}

impl LogsArgs {
    /// Stream the retained log, waiting for a running worker with `--follow`.
    ///
    /// # Errors
    ///
    /// Reports a missing run or input/output failures.
    pub fn execute(&self) -> Result<(), CommandError> {
        let state = RunState::of_task(&self.task_dir)?;
        let mut log = state.open_log()?;
        let mut output = io::stdout().lock();
        loop {
            // Check first so the final read includes the last writes.
            let running = self.follow && state.active()?;
            match io::copy(&mut log, &mut output).and_then(|_| output.flush()) {
                Ok(()) if running => thread::sleep(POLL),
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                Err(e) => {
                    return Err(GondolinError::File("stream to stdout from", state.log(), e).into());
                }
            }
        }
    }
}
