//! Manage retained Gondolin runs through the public CLI.

use super::exec::task_env;
use crate::common::{Action, Sandbox, Step, WAIT, assert_command_failure, wait_until};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::process::{Child, Output, Stdio};

const STATE: &str = "run/.agentbox-gondolin/run";
const WORKER: &[&str] = &["__vm-worker", STATE];

#[test]
fn start_background_request() {
    let home = fixture();
    let root = home.path();
    let state = root.join(STATE);
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(
        root.join("run/run.toml"),
        "agent='claude'\nmodel='opus'\neffort='high'\ndevices.kvm=true\n\
         [recovery]\nattempts=3\ntimeout_seconds=60\nresume_session=false\n\
         [gondolin]\nsdk='../sdk.mjs'\nimage='../image'\nkernel_args=['a','b']\n\
         [workspace]\nreferences.docs={path='../docs',host_path=true}\n\
         [limits]\nmemory_gib=4\ncpus=3\ndisk_gib=20",
    )
    .unwrap();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let digest = Sha256::digest(format!("login\0claude\0\0{}/image\0", root.display()));
    let disk = root.join(format!("run/.agentbox-gondolin/{digest:x}.ext4"));
    let launch: Value = serde_json::from_str(&home.launch()).unwrap();
    assert_eq!(
        launch,
        json!({
            "sdk":root.join("sdk.mjs"),"image":root.join("image"),"disk":disk,
            "command":["/data/control/agentbox","__supervise","3","60","/data/control/PROMPT.md","claude"],
            "output":root.join("run/out"),"source":null,"checkout":null,
            "references":[{"name":"docs","directory":root.join("docs"),"host_path":true}],
            "memory_gib":4,"cpus":3,"disk_gib":20,
            "background":{"control":state.join("control"),"stop_marker":state.join("stop"),
                "model":"opus","effort":"high","nested_kvm":true,"kernel_args":["a","b"]}
        })
    );
    let console = if cfg!(target_arch = "aarch64") {
        "ttyAMA0"
    } else {
        "ttyS0"
    };
    let mut env = task_env();
    env["AGENTBOX_OUT"] = json!("/workspace/out");
    env["AGENTBOX_MODEL"] = json!("opus");
    env["AGENTBOX_EFFORT"] = json!("high");
    let setup = format!(
        r#"{{"mode":"task","options":{{"workspace":"persistent","background":true,"binds":[["docs","{}/docs"]]}}}}"#,
        root.display()
    );
    assert_eq!(
        home.call(0).bridge,
        json!({
            "sdk":root.join("sdk.mjs"),"env":env,"terminal":false,"logout":null,
            "stop_marker":state.join("stop"),"rootfs":{"size":"20G"},
            "mounts":[
                {"path":"/out","source":root.join("run/out"),"kind":"writable"},
                {"path":"/refs/docs","source":root.join("docs"),"kind":"read-only"},
                {"path":"/control","source":state.join("control"),"kind":"read-only"}
            ],
            "command":["/data/control/agentbox","__guest-setup",setup,"--","/data/control/agentbox",
                "__supervise","3","60","/data/control/PROMPT.md","claude"],
            "sandbox":{"vmm":"qemu","accel":"kvm","imagePath":root.join("image"),
                "rootDiskPath":disk,"rootDiskFormat":"raw","memory":"4G","cpus":3,
                "append":format!("console={console} initramfs_async=1 a b")}
        })
    );
}

#[test]
fn start_default_background_request() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let root = home.path();
    let state = root.join(STATE);
    let plan: Value = serde_json::from_str(&home.launch()).unwrap();
    assert_eq!(
        plan["command"],
        json!([
            "/data/control/agentbox",
            "__supervise",
            "8",
            "3600",
            "/data/control/PROMPT.md",
            "codex",
            "--resume-session"
        ])
    );
    assert_eq!(plan["source"], json!(root.join("run/project")));
    assert_eq!(
        plan["background"],
        json!({"control":state.join("control"),"stop_marker":state.join("stop"),
        "model":null,"effort":null,"nested_kvm":false,"kernel_args":[]})
    );
    let mut env = task_env();
    env["AGENTBOX_OUT"] = json!("/workspace/out");
    assert_eq!(home.call(0).bridge["env"], env);
}

#[test]
fn start_registers_canonical_task() {
    for (xdg, base) in [("state", "state"), ("relative", ".local/state")] {
        let home = fixture();
        let root = home.path();
        symlink("run", root.join("alias")).unwrap();
        let mut cmd = home.command(&["start", "alias"]);
        if xdg == "relative" {
            cmd.env("XDG_STATE_HOME", xdg);
        }
        let index = home.expect(&Step::new("node", Action::Output, 0));
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{xdg}: {output:?}");
        let state = root.join(STATE);
        wait_until(|| fs::read(state.join("exit")).is_ok_and(|bytes| bytes == b"0"));
        assert_worker_command(&home, &home.call(index).bridge);
        let task = root.join("run");
        let key = Sha256::digest(task.as_os_str().as_encoded_bytes());
        let registry = root.join(base).join("agentbox/gondolin-runs");
        assert_eq!(
            fs::metadata(&registry).unwrap().mode() & 0o777,
            0o700,
            "{xdg}"
        );
        assert_eq!(
            fs::read(registry.join(format!("{key:x}.json"))).unwrap(),
            serde_json::to_vec(&task).unwrap(),
            "{xdg}"
        );
    }
}

#[test]
fn start_registry_errors() {
    let home = fixture();
    let output = home
        .command(&["start", "run"])
        .env_remove("HOME")
        .env_remove("XDG_STATE_HOME")
        .output()
        .unwrap();
    assert_eq!(
        assert_command_failure(&output),
        "no host state directory is configured\n"
    );
    let home = fixture();
    let registry = home.path().join("state/agentbox/gondolin-runs");
    fs::create_dir_all(&registry).unwrap();
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        assert_command_failure(&home.run(&["start", "run"])),
        format!(
            "Gondolin state must be a private directory owned by the current user: {}\n",
            registry.display()
        )
    );
}

#[test]
fn start_reports_failed_registry_publication() {
    let home = fixture();
    let registry = home.path().join("state/agentbox/gondolin-runs");
    let task = home.path().join("run");
    let key = Sha256::digest(task.as_os_str().as_encoded_bytes());
    let record = registry.join(format!("{key:x}.json"));
    fs::create_dir_all(&record).unwrap();
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
    let output = home.run(&["start", "run"]);
    assert!(
        assert_command_failure(&output)
            .starts_with(&format!("cannot replace {}: ", record.display()))
    );
    assert!(record.is_dir());
    fs::remove_dir(&record).unwrap();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    assert_eq!(fs::read_dir(registry).unwrap().count(), 1);
}

#[test]
fn start_reports_an_obstructed_worker_marker() {
    let home = fixture();
    let state = home.path().join(STATE);
    let marker = state.join("stop");
    fs::create_dir_all(&marker).unwrap();
    for dir in [state.parent().unwrap(), &state] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let error = fs_err::remove_file(marker).unwrap_err();
    assert_eq!(
        assert_command_failure(&home.run(&["start", "run"])),
        format!("{error}\n")
    );
}

#[test]
fn start_retained_files() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let state = home.path().join(STATE);
    for file in ["transition.lock", "worker.lock", "ready", "stop"] {
        assert_eq!(fs::read(state.join(file)).unwrap(), b"", "{file}");
    }
    assert_eq!(fs::read(state.join("exit")).unwrap(), b"143");
    assert_eq!(
        fs::metadata(state.join("output.log")).unwrap().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::read(state.join("control/PROMPT.md")).unwrap(),
        b"Run the tests."
    );
    let copied = fs::read(state.join("control/agentbox")).unwrap();
    assert!(
        copied == fs::read(env!("CARGO_BIN_EXE_agentbox")).unwrap(),
        "control binary differs from the running executable"
    );
}

#[test]
fn start_rejects_active_and_retained_runs() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert!(home.path().join(STATE).join("ready").is_file());
    assert_eq!(
        assert_command_failure(&home.run(&["start", "run"])),
        "task already has a running VM\n"
    );
    assert_eq!(
        assert_command_failure(&home.run(&["resume", "run"])),
        "only an unfinished, stopped VM can be resumed\n"
    );
    assert_success(&home, &["stop", "run"]);
    assert_success(&home, &["stop", "run"]);
    assert_eq!(
        assert_command_failure(&home.run(&["start", "run"])),
        "task already has a retained run; use resume\n"
    );
}

#[test]
fn resume_reuses_the_plan_and_refreshes_the_worker_files() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let state = home.path().join(STATE);
    let original = home.launch();
    fs::write(state.join("ready"), "stale").unwrap();
    let binary = state.join("control/agentbox");
    fs::write(&binary, "old agentbox").unwrap();
    symlink("PROGRESS.md", home.path().join("run/out/DONE")).unwrap();
    fs::write(home.path().join("run/out/PROGRESS.md"), "progress").unwrap();
    assert_success(&home, &["resume", "run"]);
    assert!(
        fs::read(binary).unwrap() == fs::read(env!("CARGO_BIN_EXE_agentbox")).unwrap(),
        "stale guest binary"
    );
    assert_eq!(home.launch(), original);
    assert_eq!(fs::read(state.join("ready")).unwrap(), b"");
    assert!(!state.join("stop").exists());
    assert!(!state.join("exit").exists());
    assert_success(&home, &["stop", "run"]);
    let logs = home.run(&["logs", "run"]);
    assert!(logs.status.success(), "{logs:?}");
    assert_eq!(
        logs.stdout,
        b"fixture started\nfixture stopped\nfixture started\nfixture stopped\n"
    );
}

#[test]
fn logs_follow_includes_output_written_while_running() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    let logs = |args: &[&str]| home.command(args).stdout(Stdio::piped()).spawn().unwrap();
    let initial = wait(logs(&["logs", "run"]));
    assert!(initial.status.success(), "{initial:?}");
    assert_eq!(initial.stdout, b"fixture started\n");
    let mut follow = logs(&["logs", "--follow", "run"]);
    let mut pipe = follow.stdout.take().unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut first = [0; 16];
        pipe.read_exact(&mut first).unwrap();
        send.send(first).unwrap();
        let mut rest = Vec::new();
        pipe.read_to_end(&mut rest).unwrap();
        rest
    });
    let first = recv
        .recv_timeout(WAIT)
        .unwrap_or_else(|_| stalled(&mut follow));
    assert_eq!(&first, b"fixture started\n");
    let early_exit = follow.try_wait().unwrap();
    assert_success(&home, &["stop", "run"]);
    assert_eq!(early_exit, None);
    let mut output = wait(follow);
    assert_eq!(output.status.code(), Some(0));
    output.stdout = [first.to_vec(), reader.join().unwrap()].concat();
    assert_eq!(output.stdout, b"fixture started\nfixture stopped\n");
}

#[test]
fn resume_applies_the_current_limits() {
    let home = fixture();
    set_limits(&home, "disk_gib = 40");
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    set_limits(&home, "memory_gib = 4\ncpus = 3\ndisk_gib = 64");
    assert_success(&home, &["resume", "run"]);
    assert_success(&home, &["stop", "run"]);
    let bridge = home.call(1).bridge;
    assert_eq!(bridge["sandbox"]["memory"], "4G");
    assert_eq!(bridge["sandbox"]["cpus"], 3);
    assert_eq!(bridge["rootfs"]["size"], "64G");
    assert_eq!(saved_limits(&home), [Some(4), Some(3), Some(64)]);
}

#[test]
fn resume_keeps_a_larger_disk() {
    let home = fixture();
    set_limits(&home, "disk_gib = 64");
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    for limits in ["disk_gib = 32", ""] {
        set_limits(&home, limits);
        assert_success(&home, &["resume", "run"]);
        assert_success(&home, &["stop", "run"]);
        assert_eq!(saved_limits(&home), [None, None, Some(64)], "{limits:?}");
    }
}

#[test]
fn resume_reports_an_invalid_manifest() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/run.toml"), "invalid").unwrap();
    let output = home.run(&["resume", "run"]);
    assert!(
        assert_command_failure(&output).contains("run.toml"),
        "{output:?}"
    );
    let logs = home.run(&["logs", "run"]);
    assert_eq!(logs.stdout, b"fixture started\nfixture stopped\n");
}

#[test]
fn resume_refuses_completed_runs() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    fs::write(home.path().join("run/out/DONE"), "").unwrap();
    let output = home.run(&["resume", "run"]);
    assert!(
        assert_command_failure(&output).contains("only an unfinished, stopped VM can be resumed")
    );
}

#[test]
fn resume_rejects_a_damaged_launch_plan() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let state = home.path().join(STATE);
    let current = home.launch();
    let extra = current.replacen('{', r#"{"extra":true,"#, 1);
    let nested = current.replace(r#""background":{"#, r#""background":{"extra":true,"#);
    let reference = current.replace(
        r#""references":[]"#,
        r#""references":[{"name":"docs","directory":"/docs","host_path":false,"extra":true}]"#,
    );
    let binary = state.join("control/agentbox");
    fs::write(&binary, "old agentbox").unwrap();
    for plan in ["{}", "{", &extra, &nested, &reference] {
        fs::write(state.join("launch.json"), plan).unwrap();
        let output = home.run(&["resume", "run"]);
        assert!(
            assert_command_failure(&output).starts_with("cannot read the saved launch plan: "),
            "{output:?}"
        );
        assert_eq!(fs::read(&binary).unwrap(), b"old agentbox");
        assert_eq!(home.launch(), plan);
    }
}

#[test]
fn start_rejects_a_socket_in_shared_input() {
    let home = fixture();
    let _socket =
        std::os::unix::net::UnixListener::bind(home.path().join("run/project/input.sock")).unwrap();
    let output = home.run(&["start", "run"]);
    assert!(assert_command_failure(&output).contains("sandbox input contains a special file"));
}

#[test]
fn vm_worker_exit_record() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
    let state = home.path().join(STATE);
    for code in [23, 1] {
        fs::remove_file(state.join("ready")).unwrap();
        let output = if code == 23 {
            let index = home.expect(&Step::new("node", Action::Output, code));
            let result = home.run(WORKER);
            assert_worker_command(&home, &home.call(index).bridge);
            assert_eq!(result.stderr, b"");
            result
        } else {
            fs::remove_file(home.path().join("bin/node")).unwrap();
            let result = home.run(WORKER);
            assert!(
                assert_command_failure(&result)
                    .starts_with("cannot run the Gondolin SDK through Node.js: ")
            );
            result
        };
        assert_eq!(output.status.code(), Some(i32::from(code)), "{code}");
        assert_eq!(output.stdout, b"", "{code}");
        assert_eq!(fs::read(state.join("ready")).unwrap(), b"", "{code}");
        assert_eq!(
            fs::read_to_string(state.join("exit")).unwrap(),
            code.to_string(),
            "{code}"
        );
    }
}

#[test]
fn vm_worker_reports_missing_state_parent() {
    let home = fixture();
    let error = fs::create_dir(home.path().join(STATE)).unwrap_err();
    assert_eq!(
        assert_command_failure(&home.run(WORKER)),
        format!("cannot create directory {STATE}: {error}\n")
    );
}

#[test]
fn vm_worker_missing_disk() {
    let home = fixture();
    let state = home.path().join(STATE);
    fs::create_dir_all(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        state.join("launch.json"),
        r#"{"sdk":"s","image":"i","command":[],"references":[]}"#,
    )
    .unwrap();
    assert_eq!(
        assert_command_failure(&home.run(WORKER)),
        "missing retained VM disk\n"
    );
    assert!(!state.join("ready").exists());
    assert!(!state.join("exit").exists());
    assert_eq!(
        assert_command_failure(&home.run(&["resume", "run"])),
        "VM worker exited before launch; see agentbox logs\n"
    );
    assert_eq!(
        fs::read(state.join("output.log")).unwrap(),
        b"ERROR [agentbox] missing retained VM disk\n"
    );
}

#[test]
fn logs_closed_stdout_exits_quietly() {
    let home = fixture();
    let state = home.path().join(STATE);
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("launch.json"), b"{").unwrap();
    fs::write(state.join("output.log"), b"line\n").unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let result = home
        .command(&["logs", "run"])
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stderr, b"");
}

#[test]
fn logs_reports_read_errors() {
    let home = fixture();
    let state = home.path().join(STATE);
    let log = state.join("output.log");
    fs::create_dir_all(&log).unwrap();
    fs::write(state.join("launch.json"), b"{").unwrap();
    let error = fs_err::read(&log).unwrap_err();
    assert_eq!(
        assert_command_failure(&home.run(&["logs", "run"])),
        format!("cannot stream to stdout from {}: {error}\n", log.display())
    );
}

#[test]
fn logs_read_bytes_without_decoding_the_plan() {
    let home = fixture();
    let state = home.path().join(STATE);
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("launch.json"), b"{").unwrap();
    let log = state.join("output.log");
    assert_eq!(
        assert_command_failure(&home.run(&["logs", "run"])),
        format!("{}\n", fs_err::File::open(&log).unwrap_err())
    );
    let bytes = b"raw\xff\0\npartial";
    fs::write(log, bytes).unwrap();
    for args in [&["logs", "run"][..], &["logs", "run", "-f"]] {
        let output = wait(
            home.command(args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(output.stdout, bytes, "{args:?}");
        assert_eq!(output.stderr, b"", "{args:?}");
    }
}

#[test]
fn resume_missing_state() {
    let home = fixture();
    for command in ["stop", "resume", "logs"] {
        assert_eq!(
            assert_command_failure(&home.run(&[command, "run"])),
            "no retained Gondolin run for this task\n",
            "{command}"
        );
    }
}

/// Create a configured Codex task with local VM assets.
pub fn fixture() -> Sandbox {
    let home = Sandbox::new();
    let root = home.path();
    fs::write(root.join("sdk.mjs"), "").unwrap();
    fs::create_dir(root.join("image")).unwrap();
    fs::write(
        root.join("run/run.toml"),
        format!(
            "{}\n[workspace]\npath = 'project'\n[limits]\nmemory_gib = 1\n",
            super::CODEX
        ),
    )
    .unwrap();
    home
}

fn set_limits(home: &Sandbox, limits: &str) {
    let manifest = home.path().join("run/run.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    let without_limits = original.split("[limits]").next().unwrap();
    fs::write(&manifest, format!("{without_limits}[limits]\n{limits}\n")).unwrap();
}

fn saved_limits(home: &Sandbox) -> [Option<u16>; 3] {
    #[derive(Deserialize)]
    struct Plan {
        memory_gib: Option<u16>,
        cpus: Option<u16>,
        disk_gib: Option<u16>,
    }
    let plan: Plan = serde_json::from_str(&home.launch()).unwrap();
    [plan.memory_gib, plan.cpus, plan.disk_gib]
}

fn wait(mut child: Child) -> Output {
    let deadline = std::time::Instant::now() + WAIT;
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            stalled(&mut child);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    child.wait_with_output().unwrap()
}

/// Reap a stalled log reader before failing the test.
fn stalled(child: &mut Child) -> ! {
    let _ = child.kill();
    child.wait().unwrap();
    panic!("logs failed to respond within {WAIT:?}");
}

/// Run a successful lifecycle command and check each worker launch.
pub fn assert_success(home: &Sandbox, args: &[&str]) {
    let call = matches!(args[0], "start" | "resume")
        .then(|| home.expect(&Step::new("node", Action::Worker, 143)));
    let result = home.run(args);
    assert!(result.status.success(), "{args:?}: {result:?}");
    assert_eq!(result.stdout, b"");
    assert_eq!(result.stderr, b"");
    if let Some(index) = call {
        wait_until(|| {
            fs::read(home.path().join("run/.agentbox-gondolin/run/output.log"))
                .is_ok_and(|bytes| bytes.ends_with(b"fixture started\n"))
        });
        let node = home.call(index);
        assert_worker_command(home, &node.bridge);
        assert_eq!(node.stdin, b"");
    }
}

fn assert_worker_command(home: &Sandbox, bridge: &Value) {
    let saved: Value = serde_json::from_str(&home.launch()).unwrap();
    assert_eq!(
        bridge["command"].as_array().unwrap()[4..],
        *saved["command"].as_array().unwrap()
    );
}
