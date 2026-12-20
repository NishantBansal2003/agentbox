//! Resume a stopped task with its original launch plan.

use super::CommandError;
use crate::runner::DONE;
use crate::runs::{self, RunState};
use crate::vm::{self, lifecycle_error};
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox resume`.
#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// Task directory used to start the sandbox.
    task_dir: PathBuf,
}

impl ResumeArgs {
    /// Restart the detached worker for an unfinished, stopped run.
    ///
    /// # Errors
    ///
    /// Reports unavailable state and runs that are active or complete.
    pub fn execute(&self) -> Result<(), CommandError> {
        let state = RunState::of_task(&self.task_dir)?;
        let _transition = vm::lock_path(&state.transition_lock())?;
        let request = state.plan()?;
        if state.active()? || runs::artifact(request.output.as_deref(), DONE)?.is_some() {
            return Err(lifecycle_error("only an unfinished, stopped VM can be resumed").into());
        }
        state.spawn_worker(true)?;
        Ok(())
    }
}
