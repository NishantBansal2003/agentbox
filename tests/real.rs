//! Opt-in VM checks. See docs/TESTING.md for the required disposable tasks.

use serde::Deserialize;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

// Allow for disk creation, cold boot and a real provider turn.
const DEADLINE: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_millis(250);
const BINARY: &str = env!("CARGO_BIN_EXE_agentbox");

#[derive(Deserialize)]
struct Health {
    phase: String,
    exit_code: Option<u8>,
}

#[test]
#[ignore = "needs KVM and a clean guest image"]
fn signed_out() {
    let (Some(sdk), Some(image)) = (asset("AGENTBOX_SDK"), asset("AGENTBOX_IMAGE")) else {
        return;
    };
    if !Path::new("/dev/kvm").exists() {
        eprintln!("Skipping VM checks because /dev/kvm is missing");
        return;
    }
    // This also tests open stdin, both workspace modes, persistent edits,
    // reference permissions and the boundary around unshared host files.
    assert!(
        Command::new("node")
            .args(["tests/gondolin-isolation.mjs", BINARY])
            .arg(&sdk)
            .arg(&image)
            .status()
            .unwrap()
            .success()
    );
    for agent in ["claude", "codex"] {
        let dir = tempfile::tempdir().unwrap();
        let task = dir.path();
        fs::write(task.join("PROMPT.md"), "Write hello.").unwrap();
        fs::write(
            task.join("run.toml"),
            format!("agent={agent:?}\n[gondolin]\nsdk={sdk:?}\nimage={image:?}\n"),
        )
        .unwrap();
        run(task, &["check"]);
        run(task, &["start"]);
        wait(task, "login-required");
        run(task, &["resume"]);
        run(task, &["stop"]);
        wait(task, "stopped");
        run(task, &["resume"]);
        wait(task, "login-required");
        run(task, &["clean", "-y"]);
        assert!(!task.join(".agentbox-gondolin").exists(), "{agent}");
        assert!(task.join("PROMPT.md").is_file());
    }
}

#[test]
#[ignore = "uses four disposable tasks signed in by the operator"]
fn signed_in() {
    if !Path::new("/dev/kvm").exists() {
        eprintln!("Skipping signed-in checks because /dev/kvm is missing");
        return;
    }
    let Some(root) = asset("AGENTBOX_SIGNED_TASKS") else {
        return;
    };
    for agent in ["claude", "codex"] {
        for kind in ["finish", "restart"] {
            let task = root.join(format!("{agent}-{kind}"));
            if !task.join("run.toml").is_file()
                || !task.join("PROMPT.md").is_file()
                || !task.join(".agentbox-gondolin").is_dir()
            {
                eprintln!("Skipping {} because it needs login", task.display());
                continue;
            }
            let out = task.join("out");
            assert!(!out.exists(), "use a fresh task at {}", task.display());
            run(&task, &["start"]);
            if kind == "restart" {
                let start = Instant::now();
                while !out.join("ready").is_file() {
                    assert_eq!(health(&task).phase, "running");
                    assert!(start.elapsed() < DEADLINE, "no ready file");
                    thread::sleep(POLL);
                }
                run(&task, &["stop"]);
                wait(&task, "stopped");
                fs::write(out.join("go"), "").unwrap();
                run(&task, &["resume"]);
            }
            wait(&task, "done");
            assert_eq!(fs::read(out.join("result")).unwrap(), b"hello\n");
            assert!(out.join("DONE").is_file());
        }
    }
}

fn asset(key: &str) -> Option<PathBuf> {
    let path = env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.exists());
    if path.is_none() {
        eprintln!("Skipping VM checks. Set {key} to an existing absolute path.");
    }
    path
}

fn run(task: &Path, args: &[&str]) -> Vec<u8> {
    let result = Command::new(BINARY).args(args).arg(task).output().unwrap();
    assert!(
        result.status.success(),
        "{args:?} failed for {} with {}",
        task.display(),
        result.status
    );
    result.stdout
}

fn health(task: &Path) -> Health {
    serde_json::from_slice(&run(task, &["health", "--json"])).unwrap()
}

fn wait(task: &Path, phase: &str) {
    let start = Instant::now();
    loop {
        let status = health(task);
        if status.phase == phase {
            if phase == "login-required" {
                assert_eq!(status.exit_code, Some(77));
            }
            return;
        }
        assert_eq!(
            status.phase,
            "running",
            "expected {phase} at {}",
            task.display()
        );
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {phase}");
        thread::sleep(POLL);
    }
}
