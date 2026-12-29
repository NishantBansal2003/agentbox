//! Build one fake per test process and share its file protocol across tests.

#[path = "protocol.rs"]
mod protocol;
pub use protocol::{Action, Call, Step};
use serde::Deserialize;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

static FAKE: OnceLock<PathBuf> = OnceLock::new();

#[derive(Deserialize)]
struct Artifact {
    executable: Option<PathBuf>,
}

impl Step {
    /// Build a named response without extra output.
    pub fn new(program: &str, action: Action, code: u8) -> Self {
        Self {
            program: program.into(),
            action,
            stdout: vec![],
            stderr: vec![],
            code,
        }
    }
}

/// Link each executable name to the same already-built binary.
pub fn install(root: &Path, programs: &[&str]) {
    let fake = FAKE.get_or_init(build);
    fs::create_dir(root.join("bin")).unwrap();
    for name in programs {
        symlink(fake, root.join("bin").join(name)).unwrap();
    }
}

/// Write the response for the invocation at index.
pub fn queue(root: &Path, index: usize, step: &Step) {
    fs::write(
        root.join(format!("step-{index}")),
        serde_json::to_vec(step).unwrap(),
    )
    .unwrap();
}

/// Decode a recorded invocation by its scenario index.
pub fn call(root: &Path, index: usize) -> Call {
    let log = fs::read_to_string(root.join("calls")).unwrap();
    serde_json::from_str(log.lines().nth(index).unwrap()).unwrap()
}

/// Filtered test builds skip examples. Ask Cargo for the executable path
/// so custom target directories and coverage builds work too.
fn build() -> PathBuf {
    let output = Command::new(std::env::var_os("CARGO").expect("Cargo runs the test suite"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--locked",
            "--offline",
            "--example",
            "agentbox-fake",
            "--message-format=json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fake build failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Artifact>(line).unwrap().executable)
        .find(|path| path.file_stem().is_some_and(|name| name == "agentbox-fake"))
        .expect("Cargo must report the built agentbox-fake executable")
}
