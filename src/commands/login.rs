//! Sign in to the agent subscription in a VM with a private credential disk.

use super::CommandError;
use crate::config::Config;
use crate::vm::{self, GondolinError, Request, SUBSCRIPTION_ENV};
use clap::Args;
use std::path::PathBuf;

/// Arguments for `agentbox login`.
#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
    /// Gondolin SDK entrypoint when signing in inside a VM.
    #[arg(long, requires = "vm_image")]
    vm_sdk: Option<PathBuf>,
    /// Already downloaded Gondolin guest assets.
    #[arg(long, requires = "vm_sdk")]
    vm_image: Option<PathBuf>,
}

impl LoginArgs {
    /// Open the provider's subscription sign-in without sharing task files.
    ///
    /// # Errors
    ///
    /// Reports incompatible settings, unsafe state or a failed login process.
    pub fn execute(&self) -> Result<(), CommandError> {
        let config = Config::load(&self.task_dir)?;
        vm::check_resource_limits(&config)?;
        let (sdk, image) = if let (Some(sdk), Some(image)) = (&self.vm_sdk, &self.vm_image) {
            (sdk.as_path(), image.as_path())
        } else {
            let assets = vm::task_assets(&config)?;
            (assets.sdk.as_path(), assets.image.as_path())
        };
        let command = std::iter::once(config.agent.name())
            .chain(config.agent.login_args().iter().copied())
            .map(str::to_owned)
            .collect();
        let mut request = Request::new(&config, sdk, image, command)?;
        let project = config
            .workspace
            .directory
            .as_deref()
            .map(|path| vm::resolve(path, "workspace", true))
            .transpose()?;
        let project = project.as_deref();
        let state = vm::checked_state_path(&config, &request.image, project, &[])?;
        let (disk, _lock) = vm::persistent_disk(
            &state,
            &config,
            &request.image,
            project,
            Some(config.agent.name()),
        )?;
        request.disk = Some(disk);
        request.login_environment = Some(SUBSCRIPTION_ENV.to_owned());
        let status = vm::run(&request)?;
        if status != 0 {
            return Err(GondolinError::LoginExit(status).into());
        }
        Ok(())
    }
}
