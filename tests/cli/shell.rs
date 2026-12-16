//! Shell mounts, resource limits and persistent copies.

use super::{VALID, check, failure, record_docker, run, setup};
use std::fs;
use std::process::Command;

#[test]
fn shell_missing_docker() {
    // At warn level the missing Docker error is visible but the volume message is hidden.
    let home = setup();
    assert!(check(&home, VALID).status.success());
    let output = Command::new(env!("CARGO_BIN_EXE_agentbox"))
        .current_dir(home.path())
        .env("PATH", home.path())
        .env("RUST_LOG", "warn")
        .args(["shell", "--persist", "run"])
        .output()
        .unwrap();
    assert!(failure(&output).starts_with("cannot start docker: "));
}

#[test]
fn shell_read_only_inputs() {
    // Record the Docker arguments without requiring a daemon or a terminal.
    let home = setup();
    let dir = home.path().canonicalize().unwrap();
    record_docker(&dir);
    fs::rename(dir.join("run/project"), dir.join("my project")).unwrap();
    fs::write(
        dir.join("run/run.toml"),
        VALID.replace("project", "../my project"),
    )
    .unwrap();
    let base = dir.display();
    for (args, target) in [
        (&["shell", "run"][..], "/workspace"),
        (&["shell", "--copy", "run"], "/source"),
    ] {
        let output = run(&home, args);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        let actual = String::from_utf8(output.stdout).unwrap();
        let mut expected = vec!["run", "--rm", "--pull=never", "--interactive"];
        let project = format!(
            "type=bind,src={base}/my project,dst={target},readonly,bind-recursive=disabled"
        );
        let prompt = format!(
            "type=bind,src={base}/run/PROMPT.md,dst=/PROMPT.md,readonly,bind-recursive=disabled"
        );
        expected.extend([
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
        ]);
        if target == "/source" {
            expected.push("--tmpfs=/workspace:exec,nosuid,nodev");
        }
        expected.extend([
            "--workdir=/workspace",
            "--mount",
            &project,
            "--mount",
            &prompt,
            "--entrypoint=/bin/sh",
            "alpine:3.23",
        ]);
        if target == "/source" {
            expected.extend(["-c", "cp -RP /source/. /workspace/ && exec /bin/sh"]);
        }
        assert_eq!(actual.lines().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn shell_invalid_inputs() {
    // Invalid runs and paths must fail before Docker is launched.
    let home = setup();
    let dir = home.path().join("run");
    let shell = || run(&home, &["shell", "run"]);
    assert!(failure(&shell()).contains("cannot read run/run.toml"));
    for name in ["a,b", "a\"b", "a\nb", "a\rb"] {
        fs::create_dir(dir.join(name)).unwrap();
        fs::write(
            dir.join("run.toml"),
            format!("agent = 'codex'\nworkspace.path = {name:?}"),
        )
        .unwrap();
        assert!(failure(&shell()).contains("Docker mount requires"));
    }
}

#[test]
fn shell_persistent_volume_identity() {
    // Reopening a run through a different spelling must preserve its edits.
    let home = setup();
    let dir = home.path().canonicalize().unwrap();
    record_docker(&dir);
    let volume = |dir_name: &str, project: &str| {
        fs::write(
            dir.join(dir_name).join("run.toml"),
            VALID.replace("project", project),
        )
        .unwrap();
        let output = run(&home, &["shell", "--persist", dir_name]);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let name = stderr
            .trim()
            .strip_prefix("INFO  [agentbox::sandbox] workspace volume: agentbox-")
            .unwrap();
        let args = String::from_utf8(output.stdout).unwrap();
        assert!(args.contains(&format!(
            "--mount\ntype=volume,src=agentbox-{name},dst=/workspace,volume-nocopy\n"
        )));
        assert!(args.contains("dst=/source,readonly,bind-recursive=disabled"));
        assert!(args.contains("dst=/PROMPT.md,readonly,bind-recursive=disabled"));
        assert!(!args.contains("--tmpfs"));
        name.to_owned()
    };
    fs::create_dir(dir.join("other")).unwrap();
    fs::write(dir.join("other/PROMPT.md"), "Other run").unwrap();
    let first = volume("run", "project");
    assert_eq!(first, volume("run/../run", "./project"));
    assert_ne!(first, volume("other", "../run/project"));
    assert_ne!(first, volume("run", "../other"));
}

#[test]
fn shell_persistent_copy_recovery() {
    // A failed initial copy must not become the next shell's working tree.
    let home = setup();
    let dir = home.path();
    record_docker(dir);
    fs::write(dir.join("run/run.toml"), VALID).unwrap();
    let output = run(&home, &["shell", "--persist", "run"]);
    let args = String::from_utf8(output.stdout).unwrap();
    let (_, script) = args.split_once("\n-ec\n").unwrap();
    let script = script.replace("/source/.", "../source/.");
    let work = dir.join("volume");
    fs::create_dir(&work).unwrap();
    let open = || {
        Command::new("/bin/sh")
            .current_dir(&work)
            .args(["-ec", &script])
            .output()
            .unwrap()
    };
    assert!(!open().status.success());
    assert!(!work.join("project").exists());
    fs::create_dir(dir.join("source")).unwrap();
    fs::write(dir.join("source/.item"), "original").unwrap();
    assert!(open().status.success());
    let copy = work.join("project/.item");
    assert_eq!(fs::read_to_string(&copy).unwrap(), "original");
    fs::write(&copy, "edited").unwrap();
    assert!(open().status.success());
    assert_eq!(fs::read_to_string(copy).unwrap(), "edited");
    assert_eq!(
        fs::read_to_string(dir.join("source/.item")).unwrap(),
        "original"
    );
}

#[test]
fn shell_resource_limits() {
    // Runs can bound memory alone or combine it with CPU and process quotas.
    let home = setup();
    record_docker(home.path());
    for (mode, limits, expected) in [
        (
            &["shell", "run"][..],
            "memory_gib = 20\nswap_gib = 2",
            vec!["--memory=20g", "--memory-swap=22g"],
        ),
        (
            &["shell", "--copy", "run"],
            "memory_gib = 16\ncpus = 6\npids = 4096",
            vec![
                "--memory=16g",
                "--memory-swap=16g",
                "--cpus=6",
                "--pids-limit=4096",
            ],
        ),
        (
            &["shell", "--persist", "run"],
            "memory_gib = 1\nswap_gib = 0\ncpus = 1\npids = 1",
            vec![
                "--memory=1g",
                "--memory-swap=1g",
                "--cpus=1",
                "--pids-limit=1",
            ],
        ),
        (&["shell", "run"], "cpus = 2", vec!["--cpus=2"]),
    ] {
        fs::write(
            home.path().join("run/run.toml"),
            format!("{VALID}\n[limits]\n{limits}"),
        )
        .unwrap();
        let output = run(&home, mode);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        let args = String::from_utf8(output.stdout).unwrap();
        let flags = args
            .lines()
            .take_while(|arg| *arg != "alpine:3.23")
            .filter(|arg| {
                arg.starts_with("--memory")
                    || arg.starts_with("--cpus")
                    || arg.starts_with("--pids")
            });
        assert_eq!(flags.collect::<Vec<_>>(), expected);
    }
}

#[test]
fn shell_local_image_and_references() {
    // Two tools can consult the same reference using different path spellings.
    let home = setup();
    let base = home.path().canonicalize().unwrap();
    record_docker(&base);
    fs::create_dir(base.join("my docs")).unwrap();
    let manifest = format!(
        "image = 'tools:1'\n{VALID}\n[workspace.references]\napi_v1 = '../my docs'\napi-2 = '~/my docs'"
    );
    fs::write(base.join("run/run.toml"), manifest).unwrap();
    let output = run(&home, &["shell", "run"]);
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let args = String::from_utf8(output.stdout).unwrap();
    assert!(args.ends_with("--entrypoint=/bin/sh\ntools:1\n"));
    let expected = ["api-2", "api_v1"].map(|name| {
        format!(
            "--mount\ntype=bind,src={}/my docs,dst=/refs/{name},readonly,bind-recursive=disabled\n",
            base.display()
        )
    });
    assert!(args.contains(&expected.concat()));
}
