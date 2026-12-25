//! Validate Claude's subscription status inside the task VM.

use super::CommandError;
use crate::runner::{RunnerError, SupervisorEvent};
use clap::Args;
use serde::Deserialize;
use std::io;

/// Hidden command that checks Claude's JSON auth status from stdin.
pub const CHECK_AUTH_COMMAND: &str = "__check-claude-auth";

/// Arguments for the internal auth check, which reads its input from stdin.
#[derive(Debug, Args)]
pub struct CheckAuthArgs {}

/// The auth method reported by Claude's status command.
/// An untagged struct variant rejects positional arrays such as
/// `["claude.ai"]`, which a plain Serde struct would accept.
#[derive(Deserialize)]
#[serde(untagged)]
enum AuthStatus {
    /// JSON object printed by Claude's auth status command.
    Report {
        /// Provider authentication method. Subscription sign-in uses claude.ai.
        #[serde(rename = "authMethod")]
        method: String,
    },
}

impl CheckAuthArgs {
    /// Accept Claude's subscription method or emit a login-required event.
    ///
    /// # Errors
    ///
    /// Reports a failure to write the login-required event.
    pub fn execute(self) -> Result<u8, CommandError> {
        let Self {} = self;
        if serde_json::from_reader::<_, AuthStatus>(io::stdin().lock())
            .is_ok_and(|AuthStatus::Report { method }| method == "claude.ai")
        {
            return Ok(0);
        }
        SupervisorEvent {
            agentbox: "login_required",
            ..SupervisorEvent::default()
        }
        .write(io::stdout().lock())
        .map_err(RunnerError::from)?;
        Ok(77)
    }
}
