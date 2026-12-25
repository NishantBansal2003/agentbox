//! Start a task's agent in a background VM.

use super::{CHECK_AUTH_COMMAND, CommandError};
use crate::agent::Agent;
use crate::config::Config;
use crate::runner::{DONE, SUPERVISE_COMMAND, SessionMode};
use crate::runs::{self, RunState};
use crate::vm::{self, Background, GondolinError, Request, SUBSCRIPTION_ENV, lifecycle_error};
use clap::Args;
use std::env;
use std::fs;
use std::path::PathBuf;

/// Guest path where the bridge mounts the run's control directory
/// read-only. `scripts/gondolin-exec.mjs` uses the same path.
const GUEST_CONTROL: &str = "/data/control";
/// Supervisor binary copied into the control directory.
const CONTROL_BINARY: &str = "agentbox";
/// Task prompt copied into the control directory.
const CONTROL_PROMPT: &str = "PROMPT.md";

/// Arguments for `agentbox start`.
#[derive(Debug, Args)]
pub struct StartArgs {
    /// Directory containing run.toml and PROMPT.md.
    task_dir: PathBuf,
}

impl StartArgs {
    /// Save the task's launch plan and start a detached VM worker.
    ///
    /// # Errors
    ///
    /// Reports invalid VM settings, insecure mounts and worker startup failures.
    pub fn execute(&self) -> Result<(), CommandError> {
        let config = Config::load(&self.task_dir)?;
        vm::check_resource_limits(&config)?;
        let assets = vm::task_assets(&config)?;
        let mut request = Request::task(
            &config,
            &assets.sdk,
            &assets.image,
            supervisor_args(&config),
        )?;
        let project = request.project();
        let private_state =
            vm::checked_state_path(&config, &request.image, project, &request.references)?;
        vm::ensure_private_directory(&private_state)?;
        let state = RunState::new(&private_state);
        vm::ensure_private_directory(state.dir())?;
        let _transition = vm::lock_path(&state.transition_lock())?;
        if state.active()? {
            return Err(lifecycle_error("task already has a running VM").into());
        }
        if state.launch_plan().exists() {
            return Err(lifecycle_error("task already has a retained run; use resume").into());
        }
        let (disk, disk_lock) = vm::persistent_disk(
            &private_state,
            &config,
            &request.image,
            project,
            Some(config.agent.name()),
        )?;
        let control = state.control();
        vm::ensure_private_directory(&control)?;
        let binary = env::current_exe().map_err(GondolinError::State)?;
        fs::copy(binary, control.join(CONTROL_BINARY)).map_err(GondolinError::State)?;
        fs::copy(&config.prompt, control.join(CONTROL_PROMPT)).map_err(GondolinError::State)?;
        fs::create_dir_all(&config.output_dir).map_err(GondolinError::State)?;
        vm::check_tree(&config.output_dir)?;
        request.disk = Some(disk);
        request.background = Some(Background {
            stop_marker: state.stop_marker(),
            control,
            model: config.model.clone(),
            effort: config.effort.clone(),
            nested_kvm: config.devices.kvm,
            kernel_args: assets.kernel_args.clone(),
        });
        runs::write_json(&state.launch_plan(), &request)?;
        runs::register(config.canonical_task_dir())?;
        // The worker acquires the disk lock before signalling readiness.
        // Keep the transition lock until that handoff is complete.
        drop(disk_lock);
        state.spawn_worker(false)?;
        Ok(())
    }
}

/// Build the guest command that checks sign-in and runs the supervisor.
fn supervisor_args(config: &Config) -> Vec<String> {
    let recovery = &config.recovery;
    let mode = if recovery.resume_session {
        SessionMode::Resume
    } else {
        SessionMode::Fresh
    };
    let auth = if matches!(config.agent, Agent::Claude) {
        format!(
            "(cd /tmp && claude auth status --json) | {GUEST_CONTROL}/{CONTROL_BINARY} {CHECK_AUTH_COMMAND}\n"
        )
    } else {
        String::new()
    };
    let shell = format!(
        "{SUBSCRIPTION_ENV}if [ -f \"$AGENTBOX_OUT/{DONE}\" ]; then exit 0; fi\n{auth}exec {GUEST_CONTROL}/{CONTROL_BINARY} {SUPERVISE_COMMAND} \"$@\""
    );
    let mut args = vec![
        "/bin/sh".into(),
        "-ec".into(),
        shell,
        "agentbox".into(),
        recovery.attempts.to_string(),
        recovery.timeout_seconds.to_string(),
        mode.as_str().into(),
        format!("{GUEST_CONTROL}/{CONTROL_PROMPT}"),
        config.agent.name().into(),
    ];
    args.extend(config.agent.start_args().into_iter().map(str::to_owned));
    args
}
