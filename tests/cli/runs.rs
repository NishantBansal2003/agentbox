//! Agent login, startup and retained run management.

use super::{VALID, assert_command_failure, check_manifest, record_docker, run_agentbox, setup};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;

#[test]
fn login_uses_subscription_without_host_bind_mounts() {
    let home = setup();
    record_docker(home.path());
    for (agent, sign_in) in [
        ("claude", "claude\nauth\nlogin\n--claudeai\n"),
        (
            "codex",
            "codex\nlogin\n-c\nforced_login_method=chatgpt\n-c\ncli_auth_credentials_store=file\n--device-auth\n",
        ),
    ] {
        fs::write(
            home.path().join("run/run.toml"),
            VALID.replace("claude", agent),
        )
        .unwrap();
        let options = |command| {
            let output = run_agentbox(&home, &[command, "run"]);
            assert_eq!(output.status.code(), Some(17), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let login = options("login");
        assert!(login.ends_with(sign_in), "{login}");
        assert!(login.contains("--network=bridge\n"));
        assert!(login.contains("--log-driver=none\n"));
        assert!(!login.contains("type=bind"));
        let home_mount = login
            .lines()
            .find(|line| line.starts_with("type=volume"))
            .unwrap();
        let start = options("start");
        assert!(start.contains(home_mount));
        for args in [&login, &start] {
            for var in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "FTP_PROXY",
                "ALL_PROXY",
                "NO_PROXY",
            ] {
                assert!(
                    args.lines().any(|arg| arg == format!("--env={var}=")),
                    "{var}"
                );
                let lower = var.to_ascii_lowercase();
                assert!(
                    args.lines().any(|arg| arg == format!("--env={lower}=")),
                    "{lower}"
                );
            }
        }
    }
}

#[test]
fn start_exposes_kvm_only_when_enabled() {
    let home = setup();
    record_docker(home.path());
    for (setting, expected) in [
        ("", false),
        ("\n[devices]\nkvm = false", false),
        ("\n[devices]\nkvm = true", true),
    ] {
        fs::write(
            home.path().join("run/run.toml"),
            format!("{VALID}{setting}"),
        )
        .unwrap();
        let output = run_agentbox(&home, &["start", "run"]);
        assert_eq!(output.status.code(), Some(17), "{setting}: {output:?}");
        let args = String::from_utf8(output.stdout).unwrap();
        let devices: Vec<_> = args
            .lines()
            .filter(|arg| arg.starts_with("--device"))
            .collect();
        assert_eq!(
            devices,
            if expected {
                &["--device=/dev/kvm:/dev/kvm:rw"][..]
            } else {
                &[]
            },
            "{setting}"
        );
        assert!(args.contains("--cap-drop=ALL\n"));
        assert!(args.contains("--security-opt=no-new-privileges\n"));
        assert!(!args.contains("--privileged\n"));
    }
}

#[test]
fn login_does_not_expose_kvm() {
    let home = setup();
    record_docker(home.path());
    fs::write(
        home.path().join("run/run.toml"),
        format!("{VALID}\n[devices]\nkvm = true"),
    )
    .unwrap();
    let output = run_agentbox(&home, &["login", "run"]);
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let args = String::from_utf8(output.stdout).unwrap();
    assert!(!args.contains("--device="), "{args}");
}

#[test]
fn start_empty_workspace_uses_bridge_network_without_a_proxy() {
    let home = setup();
    record_docker(home.path());
    fs::write(home.path().join("run/run.toml"), "agent = 'claude'").unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let args = String::from_utf8(output.stdout).unwrap();
    assert!(args.contains("--network=bridge\n"));
    assert!(!args.contains("provider.sock"));
    assert!(args.contains("claude auth status --json"));
    assert!(!args.contains("--env=ANTHROPIC_API_KEY"));
    assert!(!args.contains("--env=OPENAI_API_KEY"));
    assert!(args.contains("mkdir -p project\ncd project\n"));
    assert!(!args.contains("dst=/source"));
}

#[test]
fn start_output_directory() {
    // The run binds its existing output directory without replacing its files.
    let home = setup();
    let dir = home.path().canonicalize().unwrap().join("run");
    record_docker(home.path());
    assert!(check_manifest(&home, VALID).status.success());
    let out = dir.join("out");
    assert!(!out.exists());
    let args = |args: &[&str]| {
        let result = run_agentbox(&home, args);
        assert_eq!(result.status.code(), Some(17), "{result:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    let mount = format!(
        "type=bind,src={},dst=/workspace/out,bind-recursive=disabled\n",
        out.display()
    );
    assert!(args(&["start", "run"]).contains(&mount));
    fs::write(out.join("DONE"), "").unwrap();
    assert!(args(&["start", "run"]).contains(&mount));
    assert!(out.join("DONE").is_file());
}

#[test]
fn start_rejects_a_socket_in_shared_input() {
    let home = setup();
    fs::write(home.path().join("run/run.toml"), VALID).unwrap();
    let socket = home.path().join("run/project/host.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    assert_eq!(
        assert_command_failure(&run_agentbox(&home, &["start", "run"])),
        format!(
            "sandbox input contains a special file: {}\n",
            socket.strip_prefix(home.path()).unwrap().display()
        )
    );
}

#[test]
fn start_agent_invocation() {
    // The prompt is data on stdin, never part of the command line.
    let home = setup();
    let dir = home.path();
    record_docker(dir);
    for (agent, command) in [
        (
            "claude",
            "claude\n-p\n--dangerously-skip-permissions\n--setting-sources\n\n--strict-mcp-config\n--output-format\nstream-json\n--verbose\n",
        ),
        (
            "codex",
            "codex\nexec\n-c\nforced_login_method=chatgpt\n-c\ncli_auth_credentials_store=file\n--ignore-user-config\n--skip-git-repo-check\n--dangerously-bypass-approvals-and-sandbox\n--json\n-\n",
        ),
    ] {
        fs::write(dir.join("run/run.toml"), VALID.replace("claude", agent)).unwrap();
        let output = run_agentbox(&home, &["start", "run"]);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        let args = String::from_utf8(output.stdout).unwrap();
        let (options, script) = args.split_once("\n-ec\n").unwrap();
        assert!(options.starts_with("run\n--detach\n--init\n--pull=never\n--name\n"));
        let name = options.lines().nth(5).unwrap();
        assert!(options.contains(&format!("--label\nagentbox.run={name}\n")));
        assert!(options.contains(&format!("--label=agentbox.agent={agent}\n")));
        assert!(options.contains("dst=/agentbox,"));
        assert!(options.contains("dst=/workspace,volume-nocopy"));
        assert!(options.contains("--read-only"));
        assert!(!options.contains("--rm"));
        assert!(script.ends_with(&format!(
            "\nagentbox\n8\n3600\nresume\n/PROMPT.md\n{command}"
        )));
        assert!(script.contains("exec /agentbox __supervise \"$@\""));
        assert_eq!(
            script.contains("claude auth status --json) | /agentbox __check-claude-auth"),
            agent == "claude",
        );
        assert!(!args.contains("Run the tests."));
    }
}

#[test]
fn start_forwards_model_and_effort_to_supervisor() {
    let home = setup();
    record_docker(home.path());
    fs::write(
        home.path().join("run/run.toml"),
        format!("model = 'fixture-model'\neffort = 'high'\n{VALID}"),
    )
    .unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let args = String::from_utf8(output.stdout).unwrap();
    assert!(
        args.lines()
            .any(|arg| arg == "--env=AGENTBOX_MODEL=fixture-model")
    );
    assert!(args.lines().any(|arg| arg == "--env=AGENTBOX_EFFORT=high"));
}

#[test]
fn start_recovery() {
    // Recovery starts the supervisor with the configured session mode.
    let home = setup();
    record_docker(home.path());
    for (setting, mode) in [("", "fresh"), ("resume_session = true", "resume")] {
        let manifest = format!("{VALID}\n[recovery]\nattempts = 1\ntimeout_seconds = 5\n{setting}");
        fs::write(home.path().join("run/run.toml"), manifest).unwrap();
        let output = run_agentbox(&home, &["start", "run"]);
        let args = String::from_utf8(output.stdout).unwrap();
        assert!(args.contains(",dst=/agentbox,readonly,bind-recursive=disabled"));
        assert!(args.contains("exec /agentbox __supervise \"$@\""));
        assert!(args.contains(&format!("\n1\n5\n{mode}\n/PROMPT.md\nclaude\n")));
    }
}

#[test]
fn manage_unknown_container() {
    // Never stop an unrelated container, including one with the expected name.
    let home = setup();
    let docker = home.path().join("docker");
    let stop = || run_agentbox(&home, &["stop", "run"]);
    assert!(assert_command_failure(&stop()).contains("cannot inspect run"));
    record_docker(home.path());
    assert!(assert_command_failure(&stop()).contains("docker inspect failed"));
    for response in [
        "invalid",
        r#"{"id":"run-id","owner":"other","agent":"claude","title":"","state":{"Status":"running"}}"#,
    ] {
        fs::write(&docker, format!("#!/bin/sh\necho '{response}'\n")).unwrap();
        assert!(assert_command_failure(&stop()).contains("unexpected Docker run metadata"));
    }
}

#[test]
fn manage_rejects_extra_metadata() {
    let home = setup();
    let docker = home.path().join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
printf '{"id":"run-id","owner":"%s","agent":"claude","title":"","state":{"Status":"running"}} unexpected\n' "$5"
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let output = run_agentbox(&home, &["stop", "run"]);
    assert_eq!(
        assert_command_failure(&output),
        "unexpected Docker run metadata\n"
    );
}

#[test]
fn manage_run_states() {
    // Docker retains the run record even when the original manifest is gone.
    let home = setup();
    let dir = home.path();
    let docker = dir.join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
if [ "$1" = container ]; then
    read -r state code oom < status
    printf '{"id":"run-id","owner":"%s","isolation":"subscription-v1","agent":"claude","title":"run","state":{"Status":"%s","ExitCode":%s,"OOMKilled":%s}}\n' "$5" "$state" "$code" "${oom:-false}"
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
        let resume = run_agentbox(&home, &["resume", "run"]);
        if matches!(status, "running" | "done") {
            assert_eq!(
                assert_command_failure(&resume),
                format!("cannot resume a run in state {status}\n")
            );
        } else {
            assert_eq!(resume.stdout, b"start run-id\n");
        }
    }
    for option in ["-f", "--follow"] {
        let output = run_agentbox(&home, &["logs", option, "run"]);
        assert_eq!(output.stdout, b"logs --follow run-id\n");
    }
    for action in ["stop", "logs"] {
        let output = run_agentbox(&home, &[action, "run"]);
        assert_eq!(output.stdout, format!("{action} run-id\n").as_bytes());
    }
}
