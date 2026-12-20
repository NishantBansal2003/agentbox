//! Own a background run's VM and locks until Gondolin closes it.

use super::CommandError;
use crate::runs::RunState;
use crate::vm::{self, GondolinError, lifecycle_error};
use clap::Args;
use std::fs;
use std::path::PathBuf;

/// Internal command that holds the VM and disk locks for one invocation.
#[derive(Args, Debug)]
pub struct VmWorkerArgs {
    // Private host directory containing launch.json, worker locks, and output.
    state: PathBuf,
}

impl VmWorkerArgs {
    /// Own the run and disk locks until Gondolin closes the VM.
    ///
    /// # Errors
    ///
    /// Reports invalid state, lock failures and SDK launch errors.
    pub fn execute(&self) -> Result<u8, CommandError> {
        vm::ensure_private_directory(&self.state)?;
        let state = RunState::from_dir(self.state.clone());
        let _worker = vm::lock_path(&state.worker_lock())?;
        let request = state.plan()?;
        let disk = request
            .disk
            .as_ref()
            .ok_or_else(|| lifecycle_error("missing retained VM disk"))?;
        let _disk = vm::lock_path(&disk.with_extension("lock"))?;
        fs::write(state.ready_marker(), []).map_err(GondolinError::State)?;
        let status = vm::run(&request);
        let code = status.as_ref().copied().unwrap_or(1);
        fs::write(state.exit_record(), code.to_string()).map_err(GondolinError::State)?;
        Ok(status?)
    }
}
