//! Run an operator-supplied command in a Gondolin VM.

use super::CommandError;
use crate::config::Config;
use crate::vm::{self, GondolinError, Request};
use clap::Args;
use std::fs;
use std::path::PathBuf;

/// Arguments for `agentbox exec`.
#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Path to the pinned Gondolin SDK's dist/src/index.js.
    #[arg(long)]
    sdk: PathBuf,
    /// Directory containing already downloaded Gondolin guest assets.
    #[arg(long)]
    image: PathBuf,
    /// Keep this task's private guest disk between invocations.
    #[arg(long)]
    persist: bool,
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
    /// Guest command and its arguments.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

impl ExecArgs {
    /// Validate the task and run its command in a fresh VM.
    ///
    /// # Errors
    ///
    /// Reports invalid task settings, inaccessible assets and launch errors.
    pub fn execute(&self) -> Result<u8, CommandError> {
        let config = Config::load(&self.task_dir)?;
        vm::check_resource_limits(&config)?;
        if config.devices.kvm {
            return Err(GondolinError::UnsupportedSettings.into());
        }
        let mut request = Request::task(&config, &self.sdk, &self.image, self.command.clone())?;
        let project = request.project();
        let state = vm::checked_state_path(&config, &request.image, project, &request.references)?;
        let storage = self
            .persist
            .then(|| vm::persistent_disk(&state, &config, &request.image, project, None))
            .transpose()?;
        fs::create_dir_all(&config.output_dir).map_err(|source| GondolinError::Output {
            path: config.output_dir.clone(),
            source,
        })?;
        vm::check_tree(&config.output_dir)?;
        request.disk = storage.as_ref().map(|(disk, _lock)| disk.clone());
        Ok(vm::run(&request)?)
    }
}
