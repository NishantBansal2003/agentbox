//! Exercise job commands from outside the job directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

use tempfile::TempDir;

const VALID: &str = "agent = 'claude'\n[workspace]\npath = 'project'";

fn run(home: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agentbox"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("PATH", home.path())
        .args(args)
        .output()
        .unwrap()
}

fn job() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("job");
    fs::create_dir_all(dir.join("project")).unwrap();
    fs::write(dir.join("PROMPT.md"), "Run the tests.").unwrap();
    home
}

fn check(home: &TempDir, manifest: &str) -> Output {
    fs::write(home.path().join("job/job.toml"), manifest).unwrap();
    run(home, &["check", "job"])
}

fn failure(output: &Output) -> &str {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"");
    std::str::from_utf8(&output.stderr).unwrap()
}

#[test]
fn check_workspace_paths() {
    // The caller can run the check from any directory.
    let home = job();
    for manifest in [
        VALID.to_owned(),
        "agent = 'codex'\nworkspace.path = '~/job/project'".to_owned(),
        format!(
            "agent = 'claude'\nworkspace.path = '{}'",
            home.path().display()
        ),
    ] {
        let output = check(&home, &manifest);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"job configuration is valid\n");
        assert_eq!(output.stderr, b"");
    }
}

#[test]
fn check_invalid_manifest() {
    // Incomplete edits and misspelled keys must fail before checking paths.
    let home = job();
    for (manifest, reason) in [
        ("agent = ", "invalid job/job.toml"),
        ("workspace.path = '.'", "missing field `agent`"),
        ("agent = 'claude'", "missing field `workspace`"),
        ("agent = 'claude'\n[workspace]", "missing field `path`"),
        (&format!("extra = true\n{VALID}"), "unknown field `extra`"),
        (&format!("{VALID}\nextra = true"), "unknown field `extra`"),
        ("agent = 'other'\nworkspace.path = '.'", "expected agent"),
        (
            "agent = 'codex'\nworkspace.path = ''",
            "workspace.path must not be empty",
        ),
    ] {
        let output = check(&home, manifest);
        assert!(failure(&output).contains(reason), "{output:?}");
    }
}

#[test]
fn check_missing_or_wrong_file_type() {
    // A partially prepared job may lack files or point at the wrong kind of path.
    let home = job();
    let dir = home.path().join("job");
    assert!(failure(&run(&home, &["check", "job"])).contains("cannot read job/job.toml"));
    for path in ["absent", "PROMPT.md"] {
        let output = check(&home, &VALID.replace("project", path));
        assert_eq!(
            failure(&output),
            format!("error: workspace is not an accessible directory: job/{path}\n")
        );
    }
    let prompt = dir.join("PROMPT.md");
    fs::remove_file(&prompt).unwrap();
    let expected = "error: prompt is not an accessible file: job/PROMPT.md\n";
    assert_eq!(failure(&check(&home, VALID)), expected);
    fs::create_dir(prompt).unwrap();
    assert_eq!(failure(&check(&home, VALID)), expected);
}

#[test]
fn usage_invalid_arguments() {
    // Missing, extra and unknown arguments are CLI errors.
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["check"][..],
        &["check", "job", "extra"],
        &["other", "job"],
        &["check", "--copy", "job"],
        &["shell", "--copy"],
        &["shell", "--persist"],
        &["shell", "--copy", "--persist", "job"],
        &["check", "--persist", "job"],
        &["shell", "--unknown", "job"],
    ] {
        let output = run(&home, args);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(
            output.stderr,
            b"usage: agentbox check <job-directory>\n       agentbox shell [--copy|--persist] <job-directory>\n"
        );
    }
}

fn record_docker(dir: &std::path::Path) {
    let docker = dir.join("docker");
    fs::write(&docker, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 17\n").unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn shell_read_only_inputs() {
    // Record the Docker arguments without requiring a daemon or a terminal.
    let home = job();
    let dir = home.path().canonicalize().unwrap();
    record_docker(&dir);
    fs::rename(dir.join("job/project"), dir.join("my project")).unwrap();
    fs::write(
        dir.join("job/job.toml"),
        VALID.replace("project", "../my project"),
    )
    .unwrap();
    let base = dir.display();
    for (args, target) in [
        (&["shell", "job"][..], "/workspace"),
        (&["shell", "--copy", "job"], "/source"),
    ] {
        let output = run(&home, args);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        let actual = String::from_utf8(output.stdout).unwrap();
        let mut expected = vec!["run", "--rm", "--pull=never", "--interactive"];
        if target == "/source" {
            expected.push("--tmpfs=/workspace:exec,nosuid,nodev");
        }
        let project = format!(
            "type=bind,src={base}/my project,dst={target},readonly,bind-recursive=disabled"
        );
        let prompt = format!(
            "type=bind,src={base}/job/PROMPT.md,dst=/PROMPT.md,readonly,bind-recursive=disabled"
        );
        expected.extend([
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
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
    // Invalid jobs and paths must fail before Docker is launched.
    let home = job();
    let dir = home.path().join("job");
    let shell = || run(&home, &["shell", "job"]);
    assert!(failure(&shell()).contains("cannot read job/job.toml"));
    for name in ["a,b", "a\"b", "a\nb", "a\rb"] {
        fs::create_dir(dir.join(name)).unwrap();
        fs::write(
            dir.join("job.toml"),
            format!("agent = 'codex'\nworkspace.path = {name:?}"),
        )
        .unwrap();
        assert!(failure(&shell()).contains("Docker mount requires"));
    }
    fs::write(dir.join("job.toml"), VALID).unwrap();
    assert!(failure(&shell()).contains("cannot start docker"));
}

#[test]
fn shell_persistent_volume_identity() {
    // Reopening a job through a different spelling must preserve its edits.
    let home = job();
    let dir = home.path().canonicalize().unwrap();
    record_docker(&dir);
    let volume = |job: &str, project: &str| {
        fs::write(
            dir.join(job).join("job.toml"),
            VALID.replace("project", project),
        )
        .unwrap();
        let output = run(&home, &["shell", "--persist", job]);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let name = stderr
            .trim()
            .strip_prefix("workspace volume: agentbox-")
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
    fs::write(dir.join("other/PROMPT.md"), "Other job").unwrap();
    let first = volume("job", "project");
    assert_eq!(first, volume("job/../job", "./project"));
    assert_ne!(first, volume("other", "../job/project"));
    assert_ne!(first, volume("job", "../other"));
}

#[test]
fn shell_persistent_copy_recovery() {
    // A failed initial copy must not become the next shell's working tree.
    let home = job();
    let dir = home.path();
    record_docker(dir);
    fs::write(dir.join("job/job.toml"), VALID).unwrap();
    let output = run(&home, &["shell", "--persist", "job"]);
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
fn check_invalid_limits() {
    // A typo or invalid cap must not silently disable a requested limit.
    let home = job();
    for limits in [
        "cpu = 1",
        "cpus = 0",
        "cpus = 1.5",
        "pids = 0",
        "memory_gib = 0",
        "memory_gib = 1\nswap_gib = -1",
    ] {
        let output = check(&home, &format!("{VALID}\n[limits]\n{limits}"));
        assert!(
            failure(&output).contains("invalid job/job.toml"),
            "{output:?}"
        );
    }
    let output = check(&home, &format!("{VALID}\n[limits]\nswap_gib = 0"));
    assert_eq!(
        failure(&output),
        "error: limits.swap_gib requires limits.memory_gib\n"
    );
}

#[test]
fn shell_resource_limits() {
    // Jobs can bound memory alone or combine it with CPU and process quotas.
    let home = job();
    record_docker(home.path());
    for (mode, limits, expected) in [
        (
            &["shell", "job"][..],
            "memory_gib = 20\nswap_gib = 2",
            vec!["--memory=20g", "--memory-swap=22g"],
        ),
        (
            &["shell", "--copy", "job"],
            "memory_gib = 16\ncpus = 6\npids = 4096",
            vec![
                "--memory=16g",
                "--memory-swap=16g",
                "--cpus=6",
                "--pids-limit=4096",
            ],
        ),
        (
            &["shell", "--persist", "job"],
            "memory_gib = 1\nswap_gib = 0\ncpus = 1\npids = 1",
            vec![
                "--memory=1g",
                "--memory-swap=1g",
                "--cpus=1",
                "--pids-limit=1",
            ],
        ),
        (&["shell", "job"], "cpus = 2", vec!["--cpus=2"]),
    ] {
        fs::write(
            home.path().join("job/job.toml"),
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
    let home = job();
    let base = home.path().canonicalize().unwrap();
    record_docker(&base);
    fs::create_dir(base.join("my docs")).unwrap();
    let manifest = format!(
        "image = 'tools:1'\n{VALID}\n[workspace.references]\napi_v1 = '../my docs'\napi-2 = '~/my docs'"
    );
    fs::write(base.join("job/job.toml"), manifest).unwrap();
    let output = run(&home, &["shell", "job"]);
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let args = String::from_utf8(output.stdout).unwrap();
    assert!(args.ends_with("--entrypoint=/bin/sh\ntools:1\n"));
    for name in ["api_v1", "api-2"] {
        assert!(args.contains(&format!(
            "--mount\ntype=bind,src={}/my docs,dst=/refs/{name},readonly,bind-recursive=disabled\n",
            base.display()
        )));
    }
}

#[test]
fn check_invalid_sandbox_inputs() {
    // Reject option-like images and references that escape their mount directory.
    let home = job();
    for image in ["", "--privileged", "a b", r"a\u007f"] {
        let output = check(&home, &format!("image = \"{image}\"\n{VALID}"));
        assert!(failure(&output).contains("image must be"), "{output:?}");
    }
    for name in ["", "../project", "a,b", "docs/x"] {
        let output = check(&home, &format!("{VALID}\nreferences.'{name}' = '.'"));
        assert!(failure(&output).contains("invalid reference name"));
    }
    for path in ["", "missing", "PROMPT.md"] {
        let output = check(&home, &format!("{VALID}\nreferences.docs = '{path}'"));
        assert!(failure(&output).contains("not an accessible directory"));
    }
}
