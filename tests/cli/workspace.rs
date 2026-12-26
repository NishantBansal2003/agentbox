//! Workspace input validation shared by both VM modes.

use super::CLAUDE;
use crate::common::{Sandbox, assert_command_failure};
use std::fs;
use std::os::unix::fs::symlink;

#[test]
fn start_host_checkout_rejects_read_only_reference_inside_checkout() {
    let home = Sandbox::new();
    let dir = home.path().join("run");
    fs::create_dir_all(dir.join("project/.git/hooks")).unwrap();
    fs::write(dir.join("project/.git/config"), "").unwrap();
    fs::create_dir(dir.join("project/docs")).unwrap();
    fs::write(
        dir.join("run.toml"),
        format!("{CLAUDE}\n[workspace]\npath = 'project'\nmode = 'host'\nreferences.docs = 'project/docs'"),
    )
    .unwrap();
    let output = home.run(&["start", "run"]);
    assert_eq!(
        assert_command_failure(&output),
        "reference \"docs\" overlaps the writable host checkout\n"
    );
}

#[test]
fn start_host_checkout_rejects_read_only_reference_containing_checkout() {
    let home = Sandbox::new();
    let dir = home.path().join("run");
    let checkout = dir.join("sources/project");
    fs::create_dir_all(checkout.join(".git/hooks")).unwrap();
    fs::write(checkout.join(".git/config"), "").unwrap();
    fs::write(
        dir.join("run.toml"),
        format!("{CLAUDE}\n[workspace]\npath = 'sources/project'\nmode = 'host'\nreferences.docs = 'sources'"),
    )
    .unwrap();
    let output = home.run(&["start", "run"]);
    assert_eq!(
        assert_command_failure(&output),
        "reference \"docs\" overlaps the writable host checkout\n"
    );
}

#[test]
fn check_host_requires_workspace_path() {
    let home = Sandbox::new();
    let missing = super::check_manifest(&home, &format!("{CLAUDE}\n[workspace]\nmode = 'host'"));
    assert_eq!(
        assert_command_failure(&missing),
        "workspace.mode = 'host' requires workspace.path\n"
    );
}

#[test]
fn start_host_checkout_metadata() {
    for defect in [
        "missing metadata",
        "missing config",
        "missing hooks",
        "worktree",
        "linked config",
        "linked hooks",
    ] {
        let home = Sandbox::new();
        let git = home.path().join("run/project/.git");
        match defect {
            "missing metadata" => (),
            "worktree" => fs::write(&git, "gitdir: ../git-metadata").unwrap(),
            _ => fs::create_dir(&git).unwrap(),
        }
        if defect == "linked config" {
            symlink("../../PROMPT.md", git.join("config")).unwrap();
        } else if matches!(defect, "missing hooks" | "linked hooks") {
            fs::write(git.join("config"), "").unwrap();
        }
        if defect == "linked hooks" {
            symlink("../..", git.join("hooks")).unwrap();
        } else if matches!(defect, "missing config" | "linked config") {
            fs::create_dir(git.join("hooks")).unwrap();
        }
        fs::write(
            home.path().join("run/run.toml"),
            format!("{CLAUDE}\n[workspace]\npath = 'project'\nmode = 'host'"),
        )
        .unwrap();
        let output = home.run(&["start", "run"]);
        assert_eq!(
            assert_command_failure(&output),
            "workspace.mode = 'host' requires a standalone Git checkout with .git/config and .git/hooks: run/project\n",
            "{defect}"
        );
    }
}

#[test]
fn check_host_checkout_aliases() {
    let home = Sandbox::new();
    let task = home.path().join("run");
    fs::create_dir_all(task.join("project/.git/hooks")).unwrap();
    fs::write(task.join("project/.git/config"), "").unwrap();
    symlink("project", task.join("alias")).unwrap();
    for path in ["project", "alias"] {
        let manifest = format!(
            "{CLAUDE}\n[workspace]\npath = 'project'\nmode = 'host'\nreferences.docs = '{path}'"
        );
        let output = super::check_manifest(&home, &manifest);
        assert_eq!(
            assert_command_failure(&output),
            "reference \"docs\" overlaps the writable host checkout\n",
            "{path}"
        );
    }
}
