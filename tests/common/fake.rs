//! Play a queued test response under the name of the program being replaced.

mod protocol;
use protocol::{Action, Call, Step};
use rustix::fs::{FlockOperation, flock};
use rustix::process::{Signal, getpid, kill_process};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Request {
    image: PathBuf,
    memory_gib: Option<u16>,
    cpus: Option<u16>,
    disk_gib: Option<u16>,
    disk: Option<PathBuf>,
    background: Option<Background>,
    command: Vec<String>,
    checkout: Option<PathBuf>,
    login: bool,
    logout: Option<Logout>,
    output: Option<PathBuf>,
    source: Option<PathBuf>,
    references: Vec<(String, PathBuf)>,
    host_path_references: Vec<String>,
}

#[derive(Deserialize)]
struct Logout {
    disk: PathBuf,
    targets: [BTreeMap<String, String>; 2],
}

#[derive(Deserialize)]
struct Launch {
    sandbox: Sandbox,
    rootfs: Option<BTreeMap<String, String>>,
    control: PathBuf,
    command: Vec<String>,
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(
    tag = "mode",
    content = "options",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Setup {
    Login,
    Task {
        workspace: String,
        background: bool,
        binds: Vec<(String, PathBuf)>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Sandbox {
    vmm: String,
    accel: String,
    image_path: PathBuf,
    cpu: Option<String>,
    append: Option<String>,
    memory: Option<String>,
    cpus: Option<u16>,
    root_disk_path: Option<PathBuf>,
    root_disk_format: Option<String>,
}

#[derive(Deserialize)]
struct Background {
    nested_kvm: bool,
    kernel_args: Vec<String>,
    control: PathBuf,
    stop_marker: PathBuf,
    model: Option<String>,
    effort: Option<String>,
}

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
    };
    if call.program != "qemu" {
        io::stdin().read_to_end(&mut call.stdin).unwrap();
    }
    let step = record(root, &call);
    if call.program == "node" {
        check_node(root, &call.argv[4], step.action);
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
        Action::Request => print!("{}", args[4]),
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

fn check_node(root: &Path, json: &str, action: Action) {
    const WORKER_TIMEOUT: Duration = Duration::from_secs(5);
    for entry in fs::read_dir("/proc/self/fd").unwrap() {
        if let Ok(path) = fs::read_link(entry.unwrap().path()) {
            assert_ne!(path.extension(), Some("lock".as_ref()));
        }
    }
    let request: Request = serde_json::from_str(json).unwrap();
    check_launch(&request);
    if let Some(logout) = &request.logout {
        assert!(request.login && request.disk.is_none() && request.disk_gib.is_none());
        assert!(request.output.is_none() && request.source.is_none() && request.checkout.is_none());
        assert!(
            request.references.is_empty()
                && request.host_path_references.is_empty()
                && request.background.is_none()
        );
        assert_eq!(
            request.command,
            ["/data/control/agentbox", "__guest-logout"]
        );
        for (target, (provider, host, path)) in logout.targets.iter().zip([
            ("claude", "platform.claude.com", "/v1/oauth/token/revoke"),
            ("codex", "auth.openai.com", "/oauth/revoke"),
        ]) {
            assert_eq!(target["provider"], provider);
            assert_eq!(target["method"], "POST");
            assert_eq!(target["host"], host);
            assert_eq!(target["path"], path);
        }
        assert!(logout.disk.is_file());
        if action == Action::AddDisk {
            File::create(logout.disk.with_file_name("new.ext4")).unwrap();
        }
    }
    if let Some(disk) = request
        .disk
        .as_ref()
        .or_else(|| request.logout.as_ref().map(|l| &l.disk))
    {
        let lock = File::open(disk.with_extension("lock")).unwrap();
        assert_eq!(
            flock(&lock, FlockOperation::NonBlockingLockExclusive),
            Err(rustix::io::Errno::WOULDBLOCK)
        );
    }
    if action == Action::ReplaceLock {
        let lock = request.logout.unwrap().disk.with_extension("lock");
        fs::remove_file(&lock).unwrap();
        File::create(lock).unwrap();
    }
    if action == Action::Worker {
        let background = request.background.unwrap();
        assert!(background.control.is_dir() && request.disk.is_some());
        assert_eq!(
            request.command[..2],
            ["/data/control/agentbox", "__supervise"]
        );
        println!("fixture started");
        let start = Instant::now();
        while !background.stop_marker.exists() {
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

fn check_launch(request: &Request) {
    let launch: Launch = serde_json::from_slice(&fs::read("bridge.json").unwrap()).unwrap();
    assert_eq!(
        fs::metadata(".").unwrap().permissions().mode() & 0o777,
        0o700
    );
    check_options(request, &launch);
    if let Some(bg) = &request.background {
        assert_eq!(launch.control, bg.control);
    } else {
        assert_eq!(launch.control, env::current_dir().unwrap().join("control"));
        assert_eq!(
            launch.control.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(fs::read_dir(&launch.control).unwrap().count(), 1);
        assert!(launch.control.join("agentbox").is_file());
    }
    assert_eq!(
        launch.command[..2],
        ["/data/control/agentbox", "__guest-setup"]
    );
    assert_eq!(launch.command[3], "--");
    assert_eq!(launch.command[4..], request.command);
    let mut env = launch.env;
    assert_eq!(
        env.remove("PATH").unwrap(),
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
    );
    let setup: Setup = serde_json::from_str(&launch.command[2]).unwrap();
    match setup {
        Setup::Login => {
            assert!(env.is_empty());
            assert!(request.login);
        }
        Setup::Task {
            workspace,
            background,
            binds,
        } => {
            assert!(!request.login);
            assert_eq!(
                workspace,
                if request.checkout.is_some() {
                    "host"
                } else if request.disk.is_some() {
                    "persistent"
                } else {
                    "temporary"
                }
            );
            let bg = request.background.as_ref();
            assert_eq!(background, bg.is_some());
            assert_eq!(
                binds,
                request
                    .references
                    .iter()
                    .filter(|(key, _)| request.host_path_references.contains(key))
                    .cloned()
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                env["AGENTBOX_OUT"],
                if background {
                    "/workspace/out"
                } else {
                    "/data/out"
                }
            );
            assert_eq!(
                env["AGENTBOX_MODEL"],
                bg.and_then(|b| b.model.as_deref()).unwrap_or("")
            );
            assert_eq!(
                env["AGENTBOX_EFFORT"],
                bg.and_then(|b| b.effort.as_deref()).unwrap_or("")
            );
            assert_eq!(env.len(), 17);
        }
    }
}

fn check_options(request: &Request, launch: &Launch) {
    let sandbox = &launch.sandbox;
    assert_eq!(sandbox.vmm, "qemu");
    assert_eq!(sandbox.accel, "kvm");
    assert_eq!(sandbox.image_path, request.image);
    assert_eq!(sandbox.memory, request.memory_gib.map(|n| format!("{n}G")));
    assert_eq!(sandbox.cpus, request.cpus);
    assert_eq!(sandbox.root_disk_path, request.disk);
    assert_eq!(
        sandbox.root_disk_format.as_deref(),
        request.disk.as_ref().map(|_| "raw")
    );
    assert_eq!(
        launch.rootfs,
        request
            .disk_gib
            .map(|n| [("size".into(), format!("{n}G"))].into())
    );
    let bg = request.background.as_ref();
    let nested = bg.is_some_and(|b| b.nested_kvm);
    assert_eq!(
        sandbox.cpu.as_deref(),
        (cfg!(target_arch = "x86_64") && !nested).then_some("host,vmx=off,svm=off")
    );
    let args = bg.map_or_default(|b| b.kernel_args.as_slice());
    let console = if cfg!(target_arch = "aarch64") {
        "ttyAMA0"
    } else {
        "ttyS0"
    };
    assert_eq!(
        sandbox.append,
        (!args.is_empty())
            .then(|| format!("console={console} initramfs_async=1 {}", args.join(" ")))
    );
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
