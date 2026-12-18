//! Sign in to the agent subscription.

use super::{CommandError, exec};
use crate::config::Config;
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
    /// Open the subscription login flow in a VM with a persistent home.
    ///
    /// # Errors
    ///
    /// Returns an error if validation, disk setup or VM startup fails.
    pub fn execute(&self) -> Result<(), CommandError> {
        let config = Config::load(&self.task_dir)?;
        if let Some((sdk, image)) = self.vm_sdk.as_deref().zip(self.vm_image.as_deref()) {
            return exec::login(&config, sdk, image);
        }
        if let Some(assets) = &config.gondolin {
            return exec::login(&config, &assets.sdk, &assets.image);
        }
        Err(
            exec::GondolinError::Lifecycle("set [gondolin] sdk and image in run.toml".into())
                .into(),
        )
    }
}
