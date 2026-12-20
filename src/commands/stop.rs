//! Stop a task's background VM while keeping its disk and output.

use super::CommandError;
use crate::runs::{POLL, RunState};
use crate::vm::{self, GondolinError, lifecycle_error};
use clap::Args;
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

/// Arguments for `agentbox stop`.
#[derive(Debug, Args)]
pub struct StopArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
}

impl StopArgs {
    /// Request cancellation and wait for the VM to close.
    ///
    /// # Errors
    ///
    /// Reports missing state or a VM that fails to stop within the deadline.
    pub fn execute(&self) -> Result<(), CommandError> {
        /// How long to wait for the VM to close. A busy guest flushes its
        /// disk and shuts down QEMU after the command is cancelled, which took
        /// about 40 seconds during a package install.
        const STOP_TIMEOUT: Duration = Duration::from_secs(120);
        let state = RunState::of_task(&self.task_dir)?;
        let _transition = vm::lock_path(&state.transition_lock())?;
        state.plan()?;
        if !state.active()? {
            return Ok(());
        }
        fs::write(state.stop_marker(), []).map_err(GondolinError::State)?;
        let started = Instant::now();
        while state.active()? {
            if started.elapsed() >= STOP_TIMEOUT {
                return Err(
                    lifecycle_error("timed out waiting for the Gondolin VM to stop").into(),
                );
            }
            thread::sleep(POLL);
        }
        Ok(())
    }
}
