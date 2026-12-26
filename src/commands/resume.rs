//! Resume a stopped task with its original launch plan and current limits.

use super::CommandError;
use crate::config::Config;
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
    /// Restart the detached worker for an unfinished, stopped run, with the
    /// memory, CPU and disk limits now in run.toml.
    ///
    /// # Errors
    ///
    /// Reports an invalid run.toml, unavailable state and runs that are
    /// active or complete.
    pub fn execute(&self) -> Result<(), CommandError> {
        let config = Config::load(&self.task_dir)?;
        vm::check_resource_limits(&config)?;
        let state = RunState::of_task(&self.task_dir)?;
        let _transition = vm::lock_path(&state.transition_lock())?;
        let mut request = state.plan()?;
        if state.active()? || runs::artifact(request.output.as_deref(), DONE)?.is_some() {
            return Err(lifecycle_error("only an unfinished, stopped VM can be resumed").into());
        }
        // The embedded bridge must speak the same protocol as guest setup.
        vm::install_binary(&state.control())?;
        request.apply_limits(&config.limits);
        runs::write_json(&state.launch_plan(), &request)?;
        state.spawn_worker(true)?;
        Ok(())
    }
}
