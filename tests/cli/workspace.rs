//! Workspace mounts, resource limits and isolated project copies.

use super::{VALID, assert_command_failure, check_manifest, record_docker, run_agentbox, setup};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

#[test]
fn start_invalid_inputs() {
    // Invalid runs and paths must fail before Docker is launched.
    let home = setup();
    let dir = home.path().join("run");
    let start = || run_agentbox(&home, &["start", "run"]);
    assert!(assert_command_failure(&start()).contains("cannot read run/run.toml"));
    for name in ["a,b", "a\"b", "a\nb", "a\rb"] {
        fs::create_dir(dir.join(name)).unwrap();
        fs::write(
            dir.join("run.toml"),
            format!("agent = 'codex'\nworkspace.path = {name:?}"),
        )
        .unwrap();
        assert!(assert_command_failure(&start()).contains("Docker mount requires"));
    }
}

#[test]
fn start_persistent_volume_identity() {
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
        let output = run_agentbox(&home, &["start", dir_name]);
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
        name.to_owned()
    };
    fs::create_dir(dir.join("other")).unwrap();
    fs::write(dir.join("other/PROMPT.md"), "Other run").unwrap();
    let first = volume("run", "project");
    let task_dir = dir.join("run");
    let workspace_dir = task_dir.join("project");
    let volume_key = [
        task_dir.as_os_str().as_encoded_bytes(),
        b"\0",
        workspace_dir.as_os_str().as_encoded_bytes(),
        b"\0",
    ]
    .concat();
    assert_eq!(first, format!("{:x}", Sha256::digest(volume_key)));
    assert_eq!(first, volume("run/../run", "./project"));
    assert_ne!(first, volume("other", "../run/project"));
    assert_ne!(first, volume("run", "../other"));
}

#[test]
fn start_resource_limits() {
    // Runs can bound memory alone or combine it with CPU and process quotas.
    let home = setup();
    record_docker(home.path());
    for (limits, expected) in [
        (
            "memory_gib = 20\nswap_gib = 2",
            vec!["--memory=20g", "--memory-swap=22g"],
        ),
        (
            "memory_gib = 16\ncpus = 6\npids = 4096",
            vec![
                "--memory=16g",
                "--memory-swap=16g",
                "--cpus=6",
                "--pids-limit=4096",
            ],
        ),
        (
            "memory_gib = 1\nswap_gib = 0\ncpus = 1\npids = 1",
            vec![
                "--memory=1g",
                "--memory-swap=1g",
                "--cpus=1",
                "--pids-limit=1",
            ],
        ),
        ("cpus = 2", vec!["--cpus=2"]),
    ] {
        fs::write(
            home.path().join("run/run.toml"),
            format!("{VALID}\n[limits]\n{limits}"),
        )
        .unwrap();
        let output = run_agentbox(&home, &["start", "run"]);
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
fn start_persistent_copy_recovery() {
    // A failed initial copy must not become the next attempt's working tree.
    let home = setup();
    let dir = home.path();
    record_docker(dir);
    fs::write(dir.join("run/run.toml"), VALID).unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    let args = String::from_utf8(output.stdout).unwrap();
    let (_, script) = args.split_once("\n-ec\n").unwrap();
    let (prepare, _) = script.split_once("\ncd project\n").unwrap();
    let script = prepare.replace("/source/.", "../source/.");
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
fn start_host_checkout_mounts_work_and_git_metadata() {
    let home = setup();
    let dir = home.path().canonicalize().unwrap();
    record_docker(&dir);
    let checkout = dir.join("run/project");
    fs::create_dir_all(checkout.join(".git/hooks")).unwrap();
    fs::write(
        checkout.join(".git/config"),
        "[core]\nrepositoryformatversion = 0\n",
    )
    .unwrap();
    fs::write(dir.join("run/run.toml"), format!("{VALID}\nmode = 'host'")).unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let args = String::from_utf8(output.stdout).unwrap();
    let path = checkout.display();
    for mount in [
        format!("type=bind,src={path},dst=/workspace/project,bind-recursive=disabled"),
        format!("type=bind,src={path}/.git,dst=/workspace/project/.git,bind-recursive=disabled"),
        "type=bind,src=/dev/null,dst=/workspace/project/.git/config,readonly,bind-recursive=disabled".into(),
        "--tmpfs=/workspace/project/.git/hooks:ro,nosuid,nodev,noexec".into(),
    ] {
        assert!(args.lines().any(|line| line == mount), "{mount}");
    }
    assert!(args.contains("--workdir=/workspace/project\n"));
    assert!(!args.contains("/source"), "{args}");
}

#[test]
fn start_host_checkout_rejects_linked_worktree_metadata() {
    let home = setup();
    let dir = home.path().join("run");
    fs::write(dir.join("project/.git"), "gitdir: ../git-metadata").unwrap();
    fs::write(dir.join("run.toml"), format!("{VALID}\nmode = 'host'")).unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert!(
        assert_command_failure(&output)
            .starts_with("workspace.mode = 'host' requires a standalone Git checkout")
    );
}

#[test]
fn start_host_checkout_rejects_symlinked_git_config() {
    let home = setup();
    let dir = home.path().join("run");
    fs::create_dir_all(dir.join("project/.git/hooks")).unwrap();
    symlink("../../PROMPT.md", dir.join("project/.git/config")).unwrap();
    fs::write(dir.join("run.toml"), format!("{VALID}\nmode = 'host'")).unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert!(
        assert_command_failure(&output)
            .starts_with("workspace.mode = 'host' requires a standalone Git checkout")
    );
}

#[test]
fn start_host_checkout_rejects_symlinked_git_hooks() {
    let home = setup();
    let dir = home.path().join("run");
    fs::create_dir(dir.join("project/.git")).unwrap();
    fs::write(dir.join("project/.git/config"), "").unwrap();
    symlink("../..", dir.join("project/.git/hooks")).unwrap();
    fs::write(dir.join("run.toml"), format!("{VALID}\nmode = 'host'")).unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert!(
        assert_command_failure(&output)
            .starts_with("workspace.mode = 'host' requires a standalone Git checkout")
    );
}

#[test]
fn start_host_checkout_rejects_read_only_reference_inside_checkout() {
    let home = setup();
    let dir = home.path().join("run");
    fs::create_dir_all(dir.join("project/.git/hooks")).unwrap();
    fs::write(dir.join("project/.git/config"), "").unwrap();
    fs::create_dir(dir.join("project/docs")).unwrap();
    fs::write(
        dir.join("run.toml"),
        format!("{VALID}\nmode = 'host'\nreferences.docs = 'project/docs'"),
    )
    .unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert_eq!(
        assert_command_failure(&output),
        "reference \"docs\" overlaps the writable host checkout\n"
    );
}

#[test]
fn start_host_checkout_rejects_read_only_reference_containing_checkout() {
    let home = setup();
    let dir = home.path().join("run");
    let checkout = dir.join("sources/project");
    fs::create_dir_all(checkout.join(".git/hooks")).unwrap();
    fs::write(checkout.join(".git/config"), "").unwrap();
    fs::write(
        dir.join("run.toml"),
        "agent = 'claude'\n[workspace]\npath = 'sources/project'\nmode = 'host'\nreferences.docs = 'sources'",
    )
    .unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert_eq!(
        assert_command_failure(&output),
        "reference \"docs\" overlaps the writable host checkout\n"
    );
}

#[test]
fn start_read_only_inputs() {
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
    let output = run_agentbox(&home, &["start", "run"]);
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let args = String::from_utf8(output.stdout).unwrap();
    assert!(args.contains(&format!(
        "type=bind,src={base}/my project,dst=/source,readonly,bind-recursive=disabled"
    )));
    assert!(args.contains(&format!(
        "type=bind,src={base}/run/PROMPT.md,dst=/PROMPT.md,readonly,bind-recursive=disabled"
    )));
    assert!(args.contains("--workdir=/workspace\n"));
}

#[test]
fn start_local_image_and_references() {
    // Two tools can consult the same reference using different path spellings.
    let home = setup();
    let base = home.path().canonicalize().unwrap();
    record_docker(&base);
    fs::create_dir(base.join("my docs")).unwrap();
    let manifest = format!(
        "image = 'tools:1'\n{VALID}\n[workspace.references]\napi_v1 = '../my docs'\napi-2 = '~/my docs'"
    );
    fs::write(base.join("run/run.toml"), manifest).unwrap();
    let output = run_agentbox(&home, &["start", "run"]);
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let args = String::from_utf8(output.stdout).unwrap();
    assert!(args.contains("--entrypoint=/bin/sh\ntools:1\n"));
    let expected = ["api-2", "api_v1"].map(|name| {
        format!(
            "--mount\ntype=bind,src={}/my docs,dst=/refs/{name},readonly,bind-recursive=disabled\n",
            base.display()
        )
    });
    assert!(args.contains(&expected.concat()));
}

#[test]
fn start_missing_docker() {
    // At warn level the missing Docker error is visible but the volume message
    // is hidden.
    let home = setup();
    assert!(check_manifest(&home, VALID).status.success());
    let output = Command::new(env!("CARGO_BIN_EXE_agentbox"))
        .current_dir(home.path())
        .env("PATH", home.path())
        .env("RUST_LOG", "warn")
        .args(["start", "run"])
        .output()
        .unwrap();
    assert!(assert_command_failure(&output).starts_with("cannot start docker: "));
}
