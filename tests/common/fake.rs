//! Play a queued test response under the name of the program being replaced.

mod protocol;
use protocol::{Action, Call, Step};
use rustix::fs::{FlockOperation, flock};
use rustix::process::{Signal, getpid, kill_process};
use serde_json::Value;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    let mut args = env::args();
    let program = PathBuf::from(args.next().unwrap());
    let bin = PathBuf::from(env::var_os("PATH").unwrap());
    let root = bin.parent().unwrap();
    let mut call = Call {
        program: program.file_name().unwrap().to_str().unwrap().into(),
        argv: args.collect(),
        cwd: env::current_dir().unwrap(),
        env: env::vars().collect(),
        stdin: vec![],
        bridge: Value::Null,
    };
    if call.program != "qemu" {
        io::stdin().read_to_end(&mut call.stdin).unwrap();
    }
    if call.program == "node" {
        call.bridge = serde_json::from_slice(&fs::read("bridge.json").unwrap()).unwrap();
    }
    let step = record(root, &call);
    if call.program == "node" {
        check_node(root, &call.bridge, step.action);
    }
    let args = &call.argv;
    match step.action {
        Action::Worker | Action::Output | Action::AddDisk | Action::ReplaceLock => {}
        Action::InterruptAfterReport => {
            io::stdout().write_all(&step.stdout).unwrap();
            io::stdout().flush().unwrap();
            kill_process(rustix::process::getppid().unwrap(), Signal::INT).unwrap();
            return ExitCode::SUCCESS;
        }
        Action::Interrupt => {
            const FORWARD_TIMEOUT: Duration = Duration::from_secs(3);
            let signal = if step.code == 2 {
                Signal::INT
            } else {
                Signal::TERM
            };
            kill_process(rustix::process::getppid().unwrap(), signal).unwrap();
            thread::park_timeout(FORWARD_TIMEOUT);
            panic!("launcher failed to forward the signal");
        }
        Action::TerminalInterrupt | Action::RepeatedInterrupt => shutdown(step.action, step.code),
        Action::Signal => kill_process(getpid(), Signal::TERM).unwrap(),
        Action::Options => print_options(args),
        Action::Note => eprintln!("{}\n{}", args[0], args[1]),
        Action::Resume => {
            let resume = args
                .iter()
                .position(|s| s == "--resume")
                .unwrap_or(args.len());
            eprintln!("{}", args[resume..].join(" "));
            touch("DONE");
        }
        Action::RemoveSelf => fs::remove_file(bin.join(&call.program)).unwrap(),
        Action::Done => touch("DONE"),
        Action::Progress => touch("PROGRESS.md"),
        Action::Timeout => {
            // Longer than the supervisor test allows, to expose a broken watchdog.
            const FALLBACK: Duration = Duration::from_secs(10);
            thread::park_timeout(FALLBACK);
        }
        Action::Sample => {
            io::stdout().write_all(b"x").unwrap();
            io::stdout().flush().unwrap();
            io::stdin().read_to_end(&mut Vec::new()).unwrap();
        }
    }
    io::stdout().write_all(&step.stdout).unwrap();
    io::stderr().write_all(&step.stderr).unwrap();
    ExitCode::from(step.code)
}

/// Serialize concurrent invocations and publish the call before it blocks.
fn record(root: &Path, call: &Call) -> Step {
    let mut log = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(root.join("calls"))
        .unwrap();
    flock(&log, FlockOperation::LockExclusive).unwrap();
    let mut calls = String::new();
    log.read_to_string(&mut calls).unwrap();
    let index = calls.lines().count();
    writeln!(log, "{}", serde_json::to_string(call).unwrap()).unwrap();
    let bytes = fs::read(root.join(format!("step-{index}"))).expect("unexpected invocation");
    let step: Step = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(step.program, call.program);
    step
}

fn check_node(root: &Path, bridge: &Value, action: Action) {
    const WORKER_TIMEOUT: Duration = Duration::from_secs(5);
    for entry in fs::read_dir("/proc/self/fd").unwrap() {
        if let Ok(path) = fs::read_link(entry.unwrap().path()) {
            assert_ne!(path.extension(), Some("lock".as_ref()));
        }
    }
    assert_eq!(
        fs::metadata(".").unwrap().permissions().mode() & 0o777,
        0o700
    );
    if bridge["stop_marker"].is_null() {
        let control = Path::new("control");
        assert_eq!(
            control.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(fs::read_dir(control).unwrap().count(), 1);
        assert!(control.join("agentbox").is_file());
    }
    if let Some(path) = bridge["sandbox"]["rootDiskPath"]
        .as_str()
        .or_else(|| bridge["logout"]["disk"].as_str())
    {
        let disk = Path::new(path);
        let lock = disk.with_extension("lock");
        assert_eq!(
            flock(
                File::open(&lock).unwrap(),
                FlockOperation::NonBlockingLockExclusive
            ),
            Err(rustix::io::Errno::WOULDBLOCK)
        );
        if action == Action::AddDisk {
            File::create(disk.with_file_name("new.ext4")).unwrap();
        }
        if action == Action::ReplaceLock {
            fs::remove_file(&lock).unwrap();
            File::create(lock).unwrap();
        }
    }
    if action == Action::Worker {
        let marker = Path::new(bridge["stop_marker"].as_str().unwrap());
        println!("fixture started");
        let start = Instant::now();
        while !marker.exists() {
            assert!(
                start.elapsed() < WORKER_TIMEOUT && root.exists(),
                "worker never stopped"
            );
            thread::sleep(Duration::from_millis(10));
        }
        println!("fixture stopped");
    }
}

fn touch(name: &str) {
    File::create(PathBuf::from(env::var_os("AGENTBOX_OUT").unwrap()).join(name)).unwrap();
}

fn print_options(args: &[String]) {
    for (index, arg) in args.iter().enumerate() {
        if arg.starts_with("--model=") || arg.starts_with("--effort=") {
            eprintln!("{arg}");
        } else if arg.starts_with("model_reasoning_effort=") {
            eprintln!("{} {arg}", args[index - 1]);
        }
    }
}

fn shutdown(action: Action, code: u8) {
    use rustix::process::{getpgrp, getppid, kill_process_group};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    const TIMEOUT: Duration = Duration::from_secs(1);
    const POLL: Duration = Duration::from_millis(5);
    const FLUSH: Duration = Duration::from_millis(100);
    let signal = if code == 2 { Signal::INT } else { Signal::TERM };
    let parent = getppid().unwrap();
    let received = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal.as_raw(), received.clone()).unwrap();
    if action == Action::TerminalInterrupt {
        assert_eq!(getpgrp(), parent);
        kill_process_group(parent, signal).unwrap();
    } else {
        kill_process(parent, signal).unwrap();
    }
    let start = Instant::now();
    while !received.load(Ordering::Relaxed) {
        assert!(start.elapsed() < TIMEOUT, "no shutdown signal");
        thread::sleep(POLL);
    }
    if action == Action::RepeatedInterrupt {
        received.store(false, Ordering::Relaxed);
        kill_process(parent, signal).unwrap();
        let other = if signal == Signal::INT {
            Signal::TERM
        } else {
            Signal::INT
        };
        kill_process(parent, other).unwrap();
        let flushing = Instant::now();
        while flushing.elapsed() < FLUSH {
            assert!(!received.load(Ordering::Relaxed), "signal forwarded twice");
            thread::sleep(POLL);
        }
    }
    println!("flushed");
}
