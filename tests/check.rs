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
        &["dash", "--bad"],
        &["dash", "--bad", "job"],
        &["logs", "--invalid", "job"],
        &["status", "-f", "job"],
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
            b"usage: agentbox <check|login|start|stop|resume|status> <job-directory>\n       agentbox dash [--once] [job-directory]\n       agentbox logs [-f|--follow] <job-directory>\n       agentbox shell [--copy|--persist] <job-directory>\n"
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

#[test]
fn start_agent_invocation() {
    // The prompt is data on stdin, never part of the command line.
    let home = job();
    let dir = home.path();
    record_docker(dir);
    for (agent, command) in [
        (
            "claude",
            "claude\n-p\n--output-format\nstream-json\n--verbose\n",
        ),
        ("codex", "codex\nexec\n--json\n-\n"),
    ] {
        fs::write(dir.join("job/job.toml"), VALID.replace("claude", agent)).unwrap();
        let output = run(&home, &["start", "job"]);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        let args = String::from_utf8(output.stdout).unwrap();
        let (options, script) = args.split_once("\n-ec\n").unwrap();
        assert!(options.starts_with("run\n--detach\n--init\n--pull=never\n--name\n"));
        let name = options.lines().nth(5).unwrap();
        assert!(options.contains(&format!("--label\nagentbox.job={name}\n")));
        assert!(options.contains("dst=/workspace,volume-nocopy"));
        assert!(options.contains("--network=none\n--read-only"));
        assert!(!options.contains("--rm"));
        assert!(script.ends_with(&format!("\nagentbox\n{command}")));
        assert!(script.contains("\"$@\" < /PROMPT.md"));
        assert!(!args.contains("Run the tests."));
    }
}

#[test]
fn manage_job_states() {
    // Docker retains the job record even when the original manifest is gone.
    let home = job();
    let dir = home.path();
    let docker = dir.join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
if [ "$1" = container ]; then
    read -r state code oom < status
    printf "job-id %s %s %s %s begin end\n" "$5" "$state" "$code" "${oom:-false}"
else
    echo "$@"
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    for (state, status) in [
        ("running 0", "running"),
        ("exited 0", "done"),
        ("exited 1", "failed"),
        ("exited 137", "interrupted"),
        ("exited 137 true", "out-of-memory"),
        ("exited 143", "interrupted"),
        ("exited 75", "incomplete"),
        ("exited 76", "limited"),
        ("exited 77", "login-required"),
    ] {
        fs::write(dir.join("status"), format!("{state}\n")).unwrap();
        let output = run(&home, &["status", "job"]);
        assert!(output.status.success(), "{output:?}");
        let line = if status == "running" {
            "running  started begin".to_string()
        } else {
            let code = state.split_whitespace().nth(1).unwrap();
            format!("{status} (exit {code})  started begin  finished end")
        };
        assert_eq!(
            output.stdout,
            format!("{line}\ncontainer job-id\n").as_bytes()
        );
        let resume = run(&home, &["resume", "job"]);
        if matches!(status, "running" | "done") {
            assert_eq!(
                failure(&resume),
                format!("error: cannot resume a job in state {status}\n")
            );
        } else {
            assert_eq!(resume.stdout, b"start job-id\n");
        }
    }
    for option in ["-f", "--follow"] {
        let output = run(&home, &["logs", option, "job"]);
        assert_eq!(output.stdout, b"logs --follow job-id\n");
    }
    for action in ["stop", "logs"] {
        let output = run(&home, &[action, "job"]);
        assert_eq!(output.stdout, format!("{action} job-id\n").as_bytes());
    }
}

#[test]
fn manage_unknown_container() {
    // Never stop an unrelated container, including one with the expected name.
    let home = job();
    let docker = home.path().join("docker");
    let stop = || run(&home, &["stop", "job"]);
    assert!(failure(&stop()).contains("cannot inspect job"));
    record_docker(home.path());
    assert!(failure(&stop()).contains("docker inspect failed"));
    for response in ["invalid", "id other running 0 false begin end"] {
        fs::write(&docker, format!("#!/bin/sh\necho '{response}'\n")).unwrap();
        assert!(failure(&stop()).contains("unexpected Docker job metadata"));
    }
}

#[test]
fn start_completion_marker() {
    // Run the container's shell script locally with a harmless stand-in for the CLI.
    let home = job();
    let dir = home.path();
    record_docker(dir);
    fs::write(dir.join("job/job.toml"), VALID).unwrap();
    let result = run(&home, &["start", "job"]);
    let args = String::from_utf8(result.stdout).unwrap();
    let (_, command) = args.split_once("\n-ec\n").unwrap();
    let (script, _) = command.split_once("\nagentbox\n").unwrap();
    let script = script
        .replace("/source/.", "job/project/.")
        .replace("/PROMPT.md", "../job/PROMPT.md");
    let turn = |body: &str| {
        Command::new("/bin/sh")
            .current_dir(dir)
            .env("HOME", dir.join("home"))
            .env("AGENTBOX_OUT", dir.join("out"))
            .args(["-ec", &script, "agentbox", "/bin/sh", "-c", body])
            .output()
            .unwrap()
    };
    let unfinished = turn("cat");
    assert_eq!(unfinished.stdout, b"Run the tests.");
    assert_eq!(unfinished.status.code(), Some(75));
    assert!(dir.join("home").is_dir());
    assert_eq!(turn("exit 23").status.code(), Some(1));
    assert!(turn("touch \"$AGENTBOX_OUT/DONE\"").status.success());
    assert!(turn("exit 23").status.success());
}

#[test]
fn login_hosted_job() {
    // Login shares only the selected agent's home with its background container.
    let home = job();
    record_docker(home.path());
    let args = |action| {
        let output = run(&home, &[action, "job"]);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(check(&home, VALID).status.success());
    assert_eq!(
        failure(&run(&home, &["login", "job"])),
        "error: login requires hosted = true in job.toml\n"
    );
    for (agent, command) in [("claude", "auth\nlogin"), ("codex", "login\n--device-auth")] {
        let manifest = format!(
            "hosted = true\n{}\nreferences.docs = '.'",
            VALID.replace("claude", agent)
        );
        assert!(check(&home, &manifest).status.success());
        let login = args("login");
        assert!(login.ends_with(&format!("--entrypoint={agent}\nalpine:3.23\n{command}\n")));
        assert!(login.contains("--log-driver=none"));
        assert!(!login.contains("type=bind"));
        assert_eq!(login.matches("type=volume").count(), 1);
        let volume = login
            .lines()
            .find(|s| s.starts_with("type=volume"))
            .unwrap();
        assert!(volume.ends_with(&format!("-{agent}-home,dst=/agent-home,volume-nocopy")));
        let start = args("start");
        assert!(start.contains(volume));
        for command in [login, start] {
            assert!(command.contains("--network=bridge\n--env=HOME=/agent-home"));
            assert!(!command.contains("--network=none"));
        }
        let shell = run(&home, &["shell", "--persist", "job"]);
        let shell = String::from_utf8(shell.stdout).unwrap();
        assert!(shell.contains("--network=none"));
        assert!(!shell.contains("/agent-home"));
    }
}

#[test]
fn start_recovery() {
    // Supervision is opt-in and its bounds must be nonzero.
    let home = job();
    record_docker(home.path());
    for (attempts, timeout) in [(0, 5), (1, 0)] {
        let manifest =
            format!("{VALID}\n[recovery]\nattempts = {attempts}\ntimeout_seconds = {timeout}");
        assert!(failure(&check(&home, &manifest)).contains("invalid job/job.toml"));
    }
    for (setting, mode) in [("", "fresh"), ("resume_session = true", "resume")] {
        let manifest = format!("{VALID}\n[recovery]\nattempts = 1\ntimeout_seconds = 5\n{setting}");
        assert!(check(&home, &manifest).status.success());
        let output = run(&home, &["start", "job"]);
        let args = String::from_utf8(output.stdout).unwrap();
        assert!(args.contains("exec python3 -I -u -c \"$@\""));
        assert!(args.contains(&format!("\n1\n5\n{mode}\nclaude\n")));
    }
}

#[test]
fn supervisor_offline_fixtures() {
    // Exercise the same supervisor source that gets embedded into the binary.
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/recovery.py"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn dash_retained_jobs() {
    // Only jobs whose name matches their ownership label belong in the snapshot.
    let home = job();
    let docker = home.path().join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
case "$1" in
    ps)
        case "$5" in
            label=agentbox.job=agentbox-*) exit 0 ;;
            label=agentbox.job) ;;
            *) exit 1 ;;
        esac
        echo 'one agentbox-job agentbox-job'
        echo 'two agentbox-old agentbox-old'
        echo 'three agentbox-gone agentbox-gone'
        echo 'four wrong wrong'
        echo 'five agentbox-mismatch different'
        ;;
    container)
        case "$5" in
            one) echo '{"Status":"exited","ExitCode":0}|claude|<project>' ;;
            two) echo '{"Status":"running"}|codex|' ;;
            three) echo '{"Status":"running"}|agent|gone'; exit 1 ;;
            *) echo '{"Status":"running"}|agent|unexpected' ;;
        esac ;;
    logs)
        [ "$2" = one ] || exit 1
        echo 'garbled'
        echo '{"type":"result","usage":{"input_tokens":42}}' ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let output = run(&home, &["dash", "--once"]);
    assert!(output.status.success(), "{output:?}");
    let html = String::from_utf8(output.stdout).unwrap();
    assert_eq!(html.matches("<article>").count(), 2);
    assert!(html.contains("&lt;project&gt;</h2><b>done</b>"));
    assert!(html.contains("<td>42</td>"));
    assert!(html.contains("agentbox-old"));
    assert!(html.contains("logs unavailable"));
    let empty = run(&home, &["dash", "--once", "job"]);
    assert!(
        String::from_utf8(empty.stdout)
            .unwrap()
            .contains("No retained jobs")
    );
    fs::write(docker, "#!/bin/sh\nexit 1\n").unwrap();
    assert!(failure(&run(&home, &["dash", "--once"])).contains("cannot list Docker jobs"));
}
