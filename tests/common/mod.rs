//! Isolated CLI runs and scripted external programs.

use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Time allowed for a local worker or log reader to become ready.
pub const WAIT: Duration = Duration::from_secs(3);

/// Private working directory and ordered fake calls for a single test.
pub struct Sandbox {
    root: TempDir,
    queued: Cell<usize>,
}

/// One response consumed by the next invocation.
#[derive(Serialize, Deserialize)]
pub struct Step {
    /// Expected executable name.
    pub program: String,
    /// Operation performed by the fake before returning.
    pub action: String,
    /// Raw transcript bytes.
    pub stdout: Vec<u8>,
    /// Raw diagnostics.
    pub stderr: Vec<u8>,
    /// Process status.
    pub code: u8,
}

/// Recorded process input, before any scripted action.
#[derive(Deserialize, Debug)]
pub struct Call {
    /// Executable selected on PATH.
    pub program: String,
    /// Arguments without argv[0].
    pub argv: Vec<String>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Environment visible to the fake.
    pub env: BTreeMap<String, String>,
    /// Unmodified prompt or operator input.
    pub stdin: Vec<u8>,
}

impl Sandbox {
    /// Create task inputs, leaving output and registry absent.
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::create_dir_all(dir.join("run/project")).unwrap();
        fs::write(dir.join("run/PROMPT.md"), "Run the tests.").unwrap();
        fs::create_dir(dir.join("bin")).unwrap();
        fs::create_dir(dir.join("tmp")).unwrap();
        let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/fake.py");
        for program in ["node", "claude", "codex"] {
            symlink(fake, dir.join("bin").join(program)).unwrap();
        }
        Self {
            root,
            queued: Cell::new(0),
        }
    }

    /// Root shared by commands within this test.
    pub fn path(&self) -> &Path {
        self.root.path()
    }

    /// Build a command with no inherited host settings or executable paths.
    pub fn command(&self, args: &[&str]) -> Command {
        let dir = self.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agentbox"));
        cmd.env_clear()
            .current_dir(dir)
            .stdin(Stdio::null())
            .env("HOME", dir)
            .env("PATH", dir.join("bin"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("AGENTBOX_OUT", dir.join("out"))
            .env("TMPDIR", dir.join("tmp"))
            .env("TZ", "Asia/Kolkata")
            .args(args);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", profile);
        }
        cmd
    }

    /// Run a command to completion and capture both streams.
    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Run a command with explicit input.
    pub fn input(&self, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Queue a response and return its index in the invocation log.
    pub fn expect(&self, step: &Step) -> usize {
        let i = self.queued.get();
        fs::write(
            self.path().join(format!("step-{i}")),
            serde_json::to_vec(step).unwrap(),
        )
        .unwrap();
        self.queued.set(i + 1);
        i
    }

    /// Read a completed invocation by its scenario index.
    pub fn call(&self, index: usize) -> Call {
        let log = fs::read_to_string(self.path().join("calls")).unwrap();
        serde_json::from_str(log.lines().nth(index).unwrap()).unwrap()
    }

    /// Read the saved launch request exactly as transmitted to Node.
    pub fn launch(&self) -> String {
        fs::read_to_string(self.path().join("run/.agentbox-gondolin/run/launch.json")).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        let log = self.path().join("calls");
        let calls = if log.exists() {
            fs::read_to_string(log).unwrap()
        } else {
            String::new()
        };
        assert_eq!(
            calls.lines().count(),
            self.queued.get(),
            "unexpected or missing external invocation"
        );
        for (i, line) in calls.lines().enumerate() {
            let call: Call = serde_json::from_str(line).unwrap();
            let step: Step =
                serde_json::from_slice(&fs::read(self.path().join(format!("step-{i}"))).unwrap())
                    .unwrap();
            assert_eq!(call.program, step.program, "call {i}");
            let root = self.path();
            assert_eq!(Path::new(&call.env["PATH"]), root.join("bin"));
            if call.program == "node" {
                assert_eq!(call.cwd.parent(), Some(root.join("tmp").as_path()));
                assert_eq!(call.argv.len(), 5);
                assert_eq!(
                    call.argv[..4],
                    [
                        "--input-type=module",
                        "--eval",
                        include_str!("../../scripts/gondolin-exec.mjs"),
                        "--"
                    ]
                );
                for (key, path) in [
                    ("HOME", ""),
                    ("TMPDIR", ""),
                    ("XDG_STATE_HOME", "state"),
                    ("XDG_CACHE_HOME", "cache"),
                    ("XDG_CONFIG_HOME", "config"),
                ] {
                    assert_eq!(Path::new(&call.env[key]), call.cwd.join(path), "{key}");
                }
                assert_eq!(call.env.len(), 6);
            } else {
                assert_eq!(call.cwd, root);
                assert_eq!(Path::new(&call.env["AGENTBOX_OUT"]), root.join("out"));
                assert_eq!(call.stdin, fs::read(root.join("prompt")).unwrap());
            }
        }
    }
}

impl Step {
    /// Build a named response without extra output.
    pub fn new(program: &str, action: &str, code: u8) -> Self {
        Self {
            program: program.into(),
            action: action.into(),
            stdout: vec![],
            stderr: vec![],
            code,
        }
    }
}

/// Poll for an observable transition, failing on a stalled child.
pub fn wait_until(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < WAIT, "child failed to become ready");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Assert the CLI's runtime error contract and return the logged message.
pub fn assert_command_failure(output: &Output) -> &str {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"");
    std::str::from_utf8(&output.stderr)
        .unwrap()
        .strip_prefix("ERROR [agentbox] ")
        .expect("runtime errors must be logged to stderr")
}
