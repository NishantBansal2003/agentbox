//! Exercise cleanup through the CLI and the isolated Node fake.

use super::exec::{PATH, sandbox_options};
use super::runs::{assert_success, fixture};
use crate::common::{Action, Sandbox, Step, wait_until};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

const CLEAN: &[&str] = &["clean", "run", "-y"];
const STATE: &str = "run/.agentbox-gondolin";
const OLD: &str = "run/.agentbox-gondolin-cleaning";
const EMPTY: &str = r#"[{"provider":"claude","outcome":"absent","observations":[]},{"provider":"codex","outcome":"absent","observations":[]}]"#;
const BOTH: &str = r#"[{"provider":"claude","outcome":{"exit":0},"observations":[{"target":{"provider":"claude","method":"POST","host":"platform.claude.com","path":"/v1/oauth/token/revoke"},"status":503},{"target":{"provider":"claude","method":"POST","host":"platform.claude.com","path":"/v1/oauth/token/revoke"},"status":200}]},{"provider":"codex","outcome":{"exit":0},"observations":[{"target":{"provider":"codex","method":"POST","host":"auth.openai.com","path":"/oauth/revoke"},"status":299}]}]"#;

#[test]
fn clean_nothing_or_registry_only_keeps_standalone_done() {
    let home = fixture();
    let out = home.path().join("run/out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("DONE"), "keep").unwrap();
    assert_eq!(home.run(&["clean", "run"]).stdout, b"Nothing to clean.\n");
    let record = registration(&home);
    let result = home.run(CLEAN);
    assert!(result.status.success(), "{result:?}");
    assert!(!record.exists());
    assert_eq!(fs::read(out.join("DONE")).unwrap(), b"keep");
}

#[test]
fn clean_running_worker_is_busy_before_consent() {
    let home = fixture();
    assert_success(&home, &["start", "run"]);
    let result = home.run(&["clean", "run"]);
    assert_success(&home, &["stop", "run"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("agentbox stop")
    );
}

#[test]
fn clean_busy_current_preserves_both_directories() {
    for path in [
        "run/transition.lock",
        "run/worker.lock",
        "a.lock",
        "orphan.lock",
    ] {
        let home = task();
        let state = home.path().join(STATE);
        private(&home.path().join(OLD));
        let lock = File::create(state.join(path)).unwrap();
        lock.lock().unwrap();
        let result = home.run(CLEAN);
        assert_eq!(result.status.code(), Some(1), "{path}");
        assert_eq!(
            String::from_utf8(result.stderr).unwrap(),
            format!(
                "ERROR [agentbox] task is busy. Run agentbox stop '{}' or wait for login or exec to finish.\n",
                home.path().join("run").display()
            ),
            "{path}"
        );
        assert!(home.path().join(OLD).exists() && state.exists(), "{path}");
    }
}

#[test]
fn clean_rejects_unsafe_entries() {
    for name in [
        STATE,
        OLD,
        "run/.agentbox-gondolin/run",
        "run/.agentbox-gondolin/b.ext4",
        "run/.agentbox-gondolin/a.lock",
        "run/out",
        "state/agentbox/gondolin-runs",
    ] {
        let home = fixture();
        let root = home.path();
        if name != STATE {
            private(&root.join(STATE));
        }
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(root.join("run/project"), &path).unwrap();
        let result = home.run(CLEAN);
        assert_eq!(result.status.code(), Some(1), "{name}");
        assert!(path.is_symlink(), "{name}");
    }
    let home = fixture();
    let state = home.path().join(STATE);
    fs::create_dir(&state).unwrap();
    fs::set_permissions(state, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(home.run(CLEAN).status.code(), Some(1));
}

#[test]
fn clean_confirmation_requires_a_terminal() {
    let home = task();
    private(&home.path().join(OLD));
    let denied = home.run(&["clean", "run"]);
    assert_eq!(denied.status.code(), Some(1));
    assert!(denied.stderr.ends_with(
        b"ERROR [agentbox] confirmation requires a terminal. Use -y to skip the question.\n"
    ));
    assert!(home.path().join(OLD).exists() && home.path().join(STATE).exists());
}

#[test]
fn clean_confirmation_requires_explicit_yes() {
    for (answer, accept) in [
        ("Y\n", true),
        ("yes\n", true),
        ("yEs\n", true),
        ("n\n", false),
        ("\n", false),
        ("\x04", false),
        ("yes \n", false),
    ] {
        let home = task();
        let old = home.path().join(OLD);
        private(&old);
        if accept {
            queue(&home, EMPTY);
        }
        let (mut cmd, mut input) = home.terminal(&["clean", "run"]);
        input.write_all(answer.as_bytes()).unwrap();
        let result = cmd.output().unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(stderr.contains("Delete? [y/N] "), "{answer:?}");
        assert!(
            stderr.contains(".agentbox-gondolin-cleaning\n")
                && stderr.contains(".agentbox-gondolin\n"),
            "{stderr}"
        );
        assert_eq!(
            result.status.code(),
            Some(i32::from(!accept)),
            "{answer:?}: {stderr}"
        );
        assert_eq!(old.exists(), !accept, "{answer:?}");
        assert_eq!(home.path().join(STATE).exists(), !accept, "{answer:?}");
        if !accept {
            assert!(
                stderr.ends_with("Delete? [y/N] Nothing deleted.\n"),
                "{stderr}"
            );
            assert!(!home.path().join(STATE).join("a.lock").exists());
        }
    }
}

#[test]
fn clean_rechecks_recovery_paths_after_confirmation() {
    for change in ["new run", "output link", "registry link"] {
        let home = task();
        let root = home.path();
        fs::rename(root.join(STATE), root.join(OLD)).unwrap();
        let record = registration(&home);
        let preview = root.join("preview");
        let (mut cmd, mut input) = home.terminal(&["clean", "run"]);
        let child = cmd
            .stderr(File::create(&preview).unwrap())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        crate::common::wait_until(|| fs::read(&preview).unwrap().ends_with(b"Delete? [y/N] "));
        if change == "new run" {
            private(&root.join(STATE));
            fs::write(root.join(STATE).join("new.ext4"), "new").unwrap();
        } else {
            let path = if change == "output link" {
                root.join("run/out")
            } else {
                record.parent().unwrap().to_owned()
            };
            let saved = root.join("saved");
            fs::rename(&path, &saved).unwrap();
            symlink(saved, path).unwrap();
        }
        input.write_all(b"y\n").unwrap();
        let result = child.wait_with_output().unwrap();
        assert_eq!(result.status.code(), Some(1), "{change}");
        assert!(root.join(OLD).exists(), "{change}");
        assert_eq!(fs::read(record).unwrap(), b"registered", "{change}");
        assert_eq!(
            fs::read_dir(root.join("run/out")).unwrap().count(),
            2,
            "{change}"
        );
    }
}

#[test]
fn clean_rejects_a_directory_in_place_of_finished_progress() {
    let home = task();
    let path = home.path().join("run/out/PROGRESS.md");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let result = home.run(CLEAN);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(result.stdout, b"");
    assert_eq!(
        String::from_utf8(result.stderr)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
        format!("ERROR [agentbox] unsafe cleanup path: {}", path.display())
    );
    assert!(path.is_dir());
    assert!(home.path().join(STATE).exists());
}

#[test]
fn clean_listing_sorts_caps_escapes_and_never_follows_links() {
    let home = fixture();
    let root = home.path();
    private(&root.join(STATE));
    let out = root.join("run/out");
    fs::create_dir_all(out.join("nested/sub")).unwrap();
    fs::write(out.join("nested/sub/file"), [0; 2048]).unwrap();
    fs::write(out.join("nested/file"), [0; 512]).unwrap();
    fs::write(out.join("résumé.md\n\x1b"), [0; 1024]).unwrap();
    symlink("nested", out.join("link")).unwrap();
    for n in 0..20 {
        fs::write(out.join(format!("z{n:02}")), []).unwrap();
    }
    let result = home.run(&["clean", "run", "--yes"]);
    assert!(result.status.success(), "{result:?}");
    let stderr = String::from_utf8(result.stderr).unwrap();
    let listing = stderr.split_once("Kept:\n").unwrap().1;
    let mut expected = String::from(
        "  run.toml, PROMPT.md\n  out/ (3.5 KiB)\n    nested/  2.5 KiB  2 files\n    résumé.md\\n\\x1b  1.0 KiB\n    link  6 B\n",
    );
    for n in 0..17 {
        use std::fmt::Write as _;
        writeln!(expected, "    z{n:02}  0 B").unwrap();
    }
    expected.push_str("  3 more entries not shown\nCheck that out/ holds everything you want to keep.\nWarning: unfinished task. Results may be incomplete or include working files. This task can no longer be resumed after cleanup.\n");
    assert_eq!(listing, expected);
    assert!(out.join("link").is_symlink());
}

#[test]
fn clean_preview_excludes_finished_markers_at_listing_limit() {
    let home = task();
    let out = home.path().join("run/out");
    for n in 0..20 {
        fs::write(out.join(format!("result-{n:02}")), b"x").unwrap();
    }
    queue(&home, EMPTY);
    let result = home.run(CLEAN);
    assert!(result.status.success(), "{result:?}");
    let stderr = String::from_utf8(result.stderr).unwrap();
    let listing = stderr.split_once("Kept:\n").unwrap().1;
    assert!(
        listing.starts_with("  run.toml, PROMPT.md\n  out/ (20 B)\n"),
        "{listing}"
    );
    assert!(listing.contains("    result-19  1 B\n"));
    assert!(!listing.contains("entries not shown"), "{listing}");
    assert!(!listing.contains("unfinished"));
}

#[test]
fn clean_limits_host_report_bytes() {
    const MAX: usize = 8192;
    for n in [MAX, MAX + 1] {
        let home = task();
        queue(&home, &format!("{EMPTY:n$}"));
        let result = home.run(CLEAN);
        assert_eq!(
            result.status.code(),
            Some(i32::from(n > MAX)),
            "{n}: {result:?}"
        );
        assert_eq!(home.path().join(STATE).exists(), n > MAX, "{n}");
    }
}

#[test]
fn clean_after_a_stopped_resumed_and_finished_task() {
    let home = fixture();
    let output = home.run(&["check", "run"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"run configuration is valid\n");
    assert_eq!(output.stderr, b"");
    assert_success(&home, &["start", "run"]);
    assert_eq!(home.run(&["health", "run"]).stdout, b"phase: running\n");
    assert_eq!(home.run(&["logs", "run"]).stdout, b"fixture started\n");
    assert_success(&home, &["stop", "run"]);
    let bridge = home.call(0).bridge;
    let disk = Path::new(bridge["sandbox"]["rootDiskPath"].as_str().unwrap());
    fs::write(disk, "disk").unwrap();
    let index = home.expect(&Step::new("node", Action::Output, 0));
    let resumed = home.run(&["resume", "run"]);
    assert_eq!(resumed.status.code(), Some(0), "{resumed:?}");
    assert_eq!(resumed.stdout, b"");
    assert_eq!(resumed.stderr, b"");
    let out = home.path().join("run/out");
    fs::write(out.join("result"), "completed").unwrap();
    fs::write(out.join("DONE"), []).unwrap();
    wait_until(|| home.run(&["health", "run"]).stdout == b"phase: done\nexit code: 0\n");
    assert_eq!(home.call(index).bridge, bridge);
    queue(&home, EMPTY);
    let cleaned = home.run(CLEAN);
    assert!(cleaned.status.success(), "{cleaned:?}");
    assert_eq!(home.call(2).bridge["logout"]["disk"], json!(disk));
    assert_eq!(fs::read(out.join("result")).unwrap(), b"completed");
    assert!(!out.join("DONE").exists());
    assert!(!home.path().join(STATE).exists());
}

#[test]
fn clean_sends_isolated_logout_requests_for_all_disks() {
    let home = task();
    let root = home.path();
    let state = root.join(STATE);
    fs::write(state.join("z.ext4"), "disk2").unwrap();
    queue(&home, BOTH);
    queue(&home, EMPTY);
    let result = home.run(CLEAN);
    assert!(result.status.success(), "{result:?}");
    assert!(
        String::from_utf8(result.stdout)
            .unwrap()
            .starts_with("Signed out: claude, codex. Estimated space freed: ")
    );
    for (i, disk) in ["a.ext4", "z.ext4"].iter().enumerate() {
        let call = home.call(i);
        let mut options = sandbox_options(root);
        options["memory"] = json!("1G");
        assert_eq!(
            call.bridge,
            json!({
                "sdk":root.join("sdk.mjs"), "sandbox":options, "terminal":false,
                "stop_marker":null, "env":{"PATH":PATH},
                "mounts":[{"path":"/control","source":call.cwd.join("control"),"kind":"read-only"}],
                "command":["/data/control/agentbox","__guest-setup",r#"{"mode":"login"}"#,"--",
                    "/data/control/agentbox","__guest-logout"],
                "logout":{"disk":state.join(disk),"targets":[
                    {"provider":"claude","method":"POST","host":"platform.claude.com","path":"/v1/oauth/token/revoke"},
                    {"provider":"codex","method":"POST","host":"auth.openai.com","path":"/oauth/revoke"}
                ]}
            }),
            "{disk}"
        );
        assert_eq!(call.stdin, b"");
        assert!(!call.cwd.exists());
    }
}

#[test]
fn clean_all_disks_and_retain_results() {
    let home = task();
    let root = home.path();
    let state = root.join(STATE);
    fs::write(state.join("z.ext4"), "disk2").unwrap();
    let out = root.join("run/out");
    let record = registration(&home);
    let other = record.with_file_name("other.json");
    let manifest = fs::read(root.join("run/run.toml")).unwrap();
    let keep = [
        other,
        root.join("run/project/code"),
        root.join("reference"),
        out.join("BLOCKERS.md"),
        out.join("REPORT"),
    ];
    for path in &keep {
        fs::write(path, [0, 255]).unwrap();
    }
    symlink(root.join("reference"), state.join("outside")).unwrap();
    private(&root.join(OLD));
    queue(&home, BOTH);
    queue(&home, EMPTY);
    let result = home.run(CLEAN);
    assert!(result.status.success(), "{result:?}");
    assert!(!state.exists() && !root.join(OLD).exists() && !record.exists());
    assert!(!out.join("DONE").exists() && !out.join("PROGRESS.md").exists());
    for path in keep {
        assert_eq!(fs::read(path).unwrap(), [0, 255]);
    }
    assert_eq!(fs::read(root.join("run/run.toml")).unwrap(), manifest);
    assert_eq!(
        fs::read(root.join("run/PROMPT.md")).unwrap(),
        b"Run the tests."
    );
}

#[test]
fn clean_allows_a_fresh_login_and_start() {
    let home = task();
    queue(&home, EMPTY);
    let result = home.run(CLEAN);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(home.run(CLEAN).stdout, b"Nothing to clean.\n");
    for op in ["logs", "resume", "health"] {
        let result = home.run(&[op, "run"]);
        assert_eq!(result.status.code(), Some(1), "{op}");
        assert!(
            result
                .stderr
                .ends_with(b"no retained Gondolin run for this task\n"),
            "{op}"
        );
    }
    home.expect(&Step::new("node", Action::Output, 0));
    assert_success(&home, &["login", "run"]);
    assert_success(&home, &["start", "run"]);
    assert_success(&home, &["stop", "run"]);
}

#[test]
fn clean_interrupt_after_first_report_keeps_both_disks() {
    use std::os::unix::process::ExitStatusExt;
    let home = task();
    let state = home.path().join(STATE);
    fs::write(state.join("b.ext4"), "second").unwrap();
    let mut first = Step::new("node", Action::InterruptAfterReport, 0);
    first.stdout = BOTH.as_bytes().to_vec();
    let index = home.expect(&first);
    let result = home.run(CLEAN);
    assert_eq!(result.status.signal(), Some(2), "{result:?}");
    assert_eq!(
        home.call(index).bridge["logout"]["disk"],
        json!(state.join("a.ext4"))
    );
    assert_eq!(fs::read(state.join("a.ext4")).unwrap(), b"disk");
    assert_eq!(fs::read(state.join("b.ext4")).unwrap(), b"second");
}

#[test]
fn clean_second_disk_failure_keeps_both_disks() {
    let home = task();
    let root = home.path();
    let state = root.join(STATE);
    fs::write(state.join("b.ext4"), "second").unwrap();
    queue(&home, BOTH);
    queue(&home, &EMPTY.replace("absent", "timeout"));
    let result = home.run(CLEAN);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(result.stdout, b"");
    assert_logout_error(&result.stderr, root, "b.ext4", "claude: logout timed out");
    for (index, (disk, contents)) in [("a.ext4", "disk"), ("b.ext4", "second")]
        .iter()
        .enumerate()
    {
        assert_eq!(
            home.call(index).bridge["logout"]["disk"],
            json!(state.join(disk))
        );
        assert_eq!(fs::read(state.join(disk)).unwrap(), contents.as_bytes());
    }
}

#[test]
fn clean_failed_signout_preserves_current_run_only() {
    let missing = "claude: no matching revocation response";
    let invalid = "claude: invalid guest logout result";
    for (report, reason) in [
        (
            EMPTY.replace(
                r#""absent""#,
                r#"{"exit":0,"observations":[{"status":200}]}"#,
            ),
            "invalid logout report",
        ),
        (
            BOTH.replace("299", "300"),
            "codex: revocation returned HTTP 300",
        ),
        (
            BOTH.replace("200", "199"),
            "claude: revocation returned HTTP 199",
        ),
        (
            BOTH.replace("200", "500"),
            "claude: revocation returned HTTP 500",
        ),
        (BOTH.replace("POST", "GET"), missing),
        (
            BOTH.replace("auth.openai.com", "other"),
            "codex: no matching revocation response",
        ),
        (
            BOTH.replace("/oauth/revoke", "/wrong"),
            "codex: no matching revocation response",
        ),
        (
            BOTH.replace("exit\":0", "exit\":1"),
            "claude: logout exited 1",
        ),
        (
            BOTH.replacen("claude", "codex", 1),
            "claude: unexpected logout report",
        ),
        (
            BOTH.replace("codex", "claude"),
            "codex: unexpected logout report",
        ),
        (EMPTY.replace("\"absent\"", r#"{"exit":0}"#), missing),
        (
            EMPTY.replace("absent", "timeout"),
            "claude: logout timed out",
        ),
        (
            EMPTY.replace("absent", "unavailable"),
            "claude: cannot run provider CLI",
        ),
        (
            EMPTY.replace("absent", "invalid_store"),
            "claude: cannot check credential store",
        ),
        (EMPTY.replace("absent", "failed"), invalid),
        (BOTH.replace(r#"{"exit":0}"#, r#""absent""#), invalid),
        ("[]".into(), "incomplete logout report"),
        ("bad".into(), "invalid logout report"),
    ] {
        let home = task();
        let root = home.path();
        let record = registration(&home);
        private(&root.join(OLD));
        queue(&home, &report);
        let result = home.run(CLEAN);
        assert_eq!(result.status.code(), Some(1), "{report}");
        assert_eq!(result.stdout, b"");
        assert_logout_error(&result.stderr, root, "a.ext4", reason);
        assert!(!root.join(OLD).exists(), "{report}");
        assert_eq!(fs::read(record).unwrap(), b"registered");
        assert_eq!(fs::read(root.join(STATE).join("a.ext4")).unwrap(), b"disk");
        for name in ["DONE", "PROGRESS.md"] {
            assert_eq!(
                fs::read(root.join("run/out").join(name)).unwrap(),
                b"signal"
            );
        }
    }
}

#[test]
fn clean_inaccessible_assets_retain_disks() {
    for name in ["image", "sdk.mjs", "run/run.toml"] {
        let home = task();
        let root = home.path();
        if name == "run/run.toml" {
            fs::write(root.join(name), "invalid").unwrap();
        } else {
            fs::rename(root.join(name), root.join("moved")).unwrap();
        }
        let result = home.run(CLEAN);
        assert_eq!(result.status.code(), Some(1), "{name}");
        assert_eq!(
            fs::read(root.join(STATE).join("a.ext4")).unwrap(),
            b"disk",
            "{name}"
        );
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(!stderr.contains("\n.\n"), "{stderr}");
        assert!(stderr.ends_with(&format!(".\nYou can retry agentbox clean.\nManual deletion: rm -rf '{}'\nWarning: manual deletion may leave the token valid.\n",root.join(STATE).display())));
    }
}

#[test]
fn clean_requires_gondolin_to_sign_out_a_disk() {
    let home = task();
    fs::write(home.path().join("run/run.toml"), "agent='codex'").unwrap();
    let result = home.run(CLEAN);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8(result.stderr).unwrap().contains(
        "a.ext4: set [gondolin] sdk and image in run.toml.\nYou can retry agentbox clean."
    ));
    assert_eq!(
        fs::read(home.path().join(STATE).join("a.ext4")).unwrap(),
        b"disk"
    );
}

#[test]
fn clean_rejects_unbootable_memory_before_logout() {
    let home = task();
    fs::write(
        home.path().join("run/run.toml"),
        "agent='codex'\nlimits.memory_gib=2\n[gondolin]\nsdk='../sdk.mjs'\nimage='../image'",
    )
    .unwrap();
    let result = home.run(CLEAN);
    assert_eq!(result.status.code(), Some(1));
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("limits.memory_gib = 2 cannot boot")
    );
    assert!(home.path().join(STATE).join("a.ext4").exists());
}

#[test]
fn clean_host_mode_uses_manifest_without_requiring_checkout() {
    let home = task();
    fs::write(home.path().join("run/run.toml"),"effort='HIGH'\nworkspace.mode='host'\nworkspace.references=42\n[gondolin]\nsdk='../sdk.mjs'\nimage='../image'").unwrap();
    queue(&home, EMPTY);
    let result = home.run(CLEAN);
    assert!(result.status.success(), "{result:?}");
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(stderr.ends_with("Warning: out/ is empty.\n"), "{stderr}");
    assert!(!stderr.contains("copy mode"));
}

#[test]
fn clean_no_manifest_quotes_manual_command() {
    let home = task();
    let root = home.path();
    fs::remove_file(root.join("run/run.toml")).unwrap();
    fs::rename(root.join("run"), root.join("a 'task")).unwrap();
    let result = home.run(&["clean", "-y", "a 'task"]);
    assert_eq!(result.status.code(), Some(1));
    let stderr = String::from_utf8(result.stderr).unwrap();
    let root = root.display();
    assert!(stderr.ends_with(&format!("Warning: unknown workspace mode. Project edits may be lost.\nERROR [agentbox] cannot sign out {root}/a 'task/.agentbox-gondolin/a.ext4: failed to open file `{root}/a 'task/run.toml`: No such file or directory (os error 2).\nYou can retry agentbox clean.\nManual deletion: rm -rf '{root}/a '\"'\"'task/.agentbox-gondolin'\nWarning: manual deletion may leave the token valid.\n")),"{stderr}");
}

#[test]
fn clean_requires_complete_success_but_reports_the_first_failure() {
    for (outcome, reason) in [
        ("timeout", "claude: logout timed out"),
        ("absent", "incomplete logout report"),
    ] {
        let home = task();
        queue(
            &home,
            &format!(r#"[{{"provider":"claude","outcome":"{outcome}","observations":[]}}]"#),
        );
        let result = home.run(CLEAN);
        assert_eq!(result.status.code(), Some(1), "{outcome}");
        assert!(
            String::from_utf8(result.stderr).unwrap().contains(&format!(
                "a.ext4: {reason}.\nYou can retry agentbox clean.\n"
            )),
            "{outcome}"
        );
        assert!(home.path().join(STATE).join("a.ext4").exists(), "{outcome}");
    }
}

#[test]
fn clean_vm_error_or_added_disk_stops_deletion() {
    for (action, code) in [
        (Action::Output, 1),
        (Action::AddDisk, 0),
        (Action::ReplaceLock, 0),
    ] {
        let home = task();
        let mut step = Step::new("node", action, code);
        step.stdout = EMPTY.as_bytes().to_vec();
        home.expect(&step);
        let result = home.run(CLEAN);
        assert_eq!(result.status.code(), Some(1), "{action:?}");
        if code != 0 {
            assert!(String::from_utf8(result.stderr).unwrap().contains(
                "VM did not start (exit 1). Check KVM, SDK and image. The disk may be damaged."
            ));
        }
        assert!(home.path().join(STATE).join("a.ext4").is_file());
    }
}

#[test]
fn clean_recovery_skips_logout_and_finishes_in_order() {
    for stage in 0..=3 {
        let home = task();
        let root = home.path();
        let record = registration(&home);
        fs::rename(root.join(STATE), root.join(OLD)).unwrap();
        for path in [
            record.clone(),
            root.join("run/out/PROGRESS.md"),
            root.join("run/out/DONE"),
        ]
        .iter()
        .take(stage)
        {
            fs::remove_file(path).unwrap();
        }
        let result = home.run(CLEAN);
        assert!(result.status.success(), "{stage}: {result:?}");
        assert!(!record.exists() && !root.join(OLD).exists());
        assert_eq!(fs::read_dir(root.join("run/out")).unwrap().count(), 0);
    }
}

#[test]
fn clean_diskless_unfinished_needs_no_assets() {
    let home = task();
    let root = home.path();
    fs::remove_file(root.join("run/run.toml")).unwrap();
    fs::remove_file(root.join(STATE).join("a.ext4")).unwrap();
    fs::remove_file(root.join("run/out/DONE")).unwrap();
    symlink("PROGRESS.md", root.join("run/out/DONE")).unwrap();
    let result = home.run(CLEAN);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        fs::read(root.join("run/out/PROGRESS.md")).unwrap(),
        b"signal"
    );
    assert!(root.join("run/out/DONE").is_symlink());
}

#[test]
fn clean_warns_without_creating_missing_output() {
    let home = fixture();
    let state = home.path().join(STATE);
    private(&state);
    let disk = state.join("login.ext4");
    fs::write(&disk, "disk").unwrap();
    queue(&home, EMPTY);
    let result = home.run(CLEAN);
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(home.call(0).bridge["logout"]["disk"], json!(disk));
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(
        stderr
            .lines()
            .any(|line| line == "Warning: out/ is missing."),
        "{stderr}"
    );
    assert!(!state.exists());
    assert!(!home.path().join("run/out").exists());
}

#[test]
fn clean_reports_allocated_blocks_and_keeps_unfinished_signals() {
    let home = fixture();
    let state = home.path().join(STATE);
    private(&state);
    let disk = state.join("sparse.ext4");
    File::create(&disk).unwrap().set_len(1 << 30).unwrap();
    fs::write(state.join("data"), [0; 8192]).unwrap();
    let total = [&state, &disk, &state.join("data")]
        .map(|p| p.metadata().unwrap().blocks() * 512)
        .into_iter()
        .sum::<u64>();
    let out = home.path().join("run/out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("PROGRESS.md"), "plan").unwrap();
    queue(&home, EMPTY);
    let result = home.run(CLEAN);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!(
            "Signed out: none this run. Estimated space freed: {}.0 KiB. Kept {}/\n",
            total / 1024,
            out.display()
        )
    );
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(stderr.contains("    PROGRESS.md  4 B\n"), "{stderr}");
    assert!(stderr.contains("Warning: copy mode."));
    assert!(stderr.contains("Warning: unfinished task."));
    assert_eq!(fs::read(out.join("PROGRESS.md")).unwrap(), b"plan");
}

#[test]
fn clean_stops_if_registry_cannot_be_removed() {
    let home = task();
    let record = registration(&home);
    fs::remove_file(&record).unwrap();
    fs::create_dir(&record).unwrap();
    queue(&home, EMPTY);
    assert_eq!(home.run(CLEAN).status.code(), Some(1));
    assert!(home.path().join(OLD).exists());
    assert_eq!(
        fs::read_dir(home.path().join("run/out")).unwrap().count(),
        2
    );
    fs::remove_dir(record).unwrap();
    assert!(home.run(CLEAN).status.success());
}

#[test]
fn clean_hidden_helper_rejects_an_unknown_provider() {
    let result = fixture().run(&["__guest-logout", "other"]);
    assert_eq!(result.status.code(), Some(2));
    assert_eq!(
        result.stderr,
        b"error: invalid value 'other' for '<PROVIDER>'\n  [possible values: claude, codex]\n"
    );
}

#[test]
fn clean_hidden_helper_refuses_host_execution() {
    let home = fixture();
    let result = home
        .command(&["__guest-logout", "codex"])
        .env("HOME", "/var/lib/agentbox/auth")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(
        result.stderr,
        b"ERROR [agentbox] logout helper requires guest setup\n"
    );
}

fn assert_logout_error(stderr: &[u8], root: &Path, disk: &str, reason: &str) {
    let state = root.join(STATE);
    let state = state.display();
    let expected = format!(
        "ERROR [agentbox] cannot sign out {state}/{disk}: {reason}.\n\
         You can retry agentbox clean.\nManual deletion: rm -rf '{state}'\n\
         Warning: manual deletion may leave the token valid.\n"
    );
    let stderr = std::str::from_utf8(stderr).unwrap();
    assert!(
        stderr.ends_with(&expected),
        "{stderr}expected suffix {expected}"
    );
}

fn task() -> Sandbox {
    let home = fixture();
    let root = home.path();
    let state = root.join(STATE);
    private(&state);
    private(&state.join("run"));
    fs::write(state.join("run/launch.json"), "{").unwrap();
    fs::write(state.join("a.ext4"), "disk").unwrap();
    fs::create_dir(root.join("run/out")).unwrap();
    for name in ["DONE", "PROGRESS.md"] {
        fs::write(root.join("run/out").join(name), "signal").unwrap();
    }
    home
}

fn registration(home: &Sandbox) -> PathBuf {
    let root = home.path();
    let key = Sha256::digest(root.join("run").as_os_str().as_encoded_bytes());
    let record = root
        .join("state/agentbox/gondolin-runs")
        .join(format!("{key:x}.json"));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(record.parent().unwrap())
        .unwrap();
    fs::write(&record, "registered").unwrap();
    record
}

fn private(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn queue(home: &Sandbox, report: &str) {
    let mut step = Step::new("node", Action::Output, 0);
    step.stdout = report.as_bytes().to_vec();
    home.expect(&step);
}
