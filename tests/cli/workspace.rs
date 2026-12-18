//! Workspace input validation shared by both VM modes.

use super::{VALID, assert_command_failure, run_agentbox, setup};
use std::fs;
use std::os::unix::fs::symlink;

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
