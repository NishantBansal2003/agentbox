//! Process inputs and responses shared by the test harness and Rust fake.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Side effect performed before returning scripted output.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Return the supplied streams and status.
    Output,
    /// Add a disk while cleanup is signing out.
    AddDisk,
    /// Interrupt cleanup as soon as a disk's report has been written.
    InterruptAfterReport,
    /// Replace a locked disk guard before the final scan.
    ReplaceLock,
    /// Wait for the worker stop marker.
    Worker,
    /// Terminate by signal.
    Signal,
    /// Interrupt the launcher and wait for it to forward the signal.
    Interrupt,
    /// Simulate one Ctrl-C reaching both the launcher and the bridge.
    TerminalInterrupt,
    /// Interrupt the launcher again while the bridge flushes.
    RepeatedInterrupt,
    /// Report the model and effort flags.
    Options,
    /// Report the provider's environment note.
    Note,
    /// Report the resume arguments and finish.
    Resume,
    /// Simulate a provider disappearing after preflight.
    RemoveSelf,
    /// Write DONE.
    Done,
    /// Create the progress file.
    Progress,
    /// Wait for the watchdog.
    Timeout,
    /// Signal readiness and wait while the dashboard samples this process.
    Sample,
}

/// One response consumed by the next invocation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    /// Expected executable name.
    pub program: String,
    /// Operation performed by the fake before returning.
    pub action: Action,
    /// Raw transcript bytes.
    pub stdout: Vec<u8>,
    /// Raw diagnostics.
    pub stderr: Vec<u8>,
    /// Process status.
    pub code: u8,
}

/// Recorded process input, before any scripted action.
#[derive(Serialize, Deserialize, Debug)]
pub struct Call {
    /// Executable selected on PATH.
    pub program: String,
    /// Arguments without argv[0].
    pub argv: Vec<String>,
    /// Contents of bridge.json for Node, null for other programs.
    pub bridge: serde_json::Value,
    /// Working directory.
    pub cwd: PathBuf,
    /// Environment visible to the fake.
    pub env: BTreeMap<String, String>,
    /// Unmodified prompt or operator input.
    pub stdin: Vec<u8>,
}
