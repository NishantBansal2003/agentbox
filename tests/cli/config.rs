//! Run configuration and workspace validation.

use std::fs;

use super::{VALID, check, failure, run, setup};

#[test]
fn check_workspace_paths() {
    // The caller can run the check from any directory.
    let home = setup();
    for manifest in [
        VALID.to_owned(),
        "agent = 'codex'\nworkspace.path = '~/run/project'".to_owned(),
        format!(
            "agent = 'claude'\nworkspace.path = '{}'",
            home.path().join("run/project").display()
        ),
    ] {
        let output = check(&home, &manifest);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"run configuration is valid\n");
        assert_eq!(output.stderr, b"");
    }
}

#[test]
fn check_invalid_manifest() {
    // Incomplete edits and misspelled keys must fail before checking paths.
    let home = setup();
    for (manifest, reason) in [
        ("agent = ", "invalid run/run.toml"),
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
    // A partially prepared run may lack files or point at the wrong kind of path.
    let home = setup();
    let dir = home.path().join("run");
    assert!(failure(&run(&home, &["check", "run"])).contains("cannot read run/run.toml"));
    for path in ["absent", "PROMPT.md"] {
        let output = check(&home, &VALID.replace("project", path));
        assert_eq!(
            failure(&output),
            format!("workspace is not an accessible directory: run/{path}\n")
        );
    }
    let prompt = dir.join("PROMPT.md");
    fs::remove_file(&prompt).unwrap();
    let expected = "prompt is not an accessible file: run/PROMPT.md\n";
    assert_eq!(failure(&check(&home, VALID)), expected);
    fs::create_dir(prompt).unwrap();
    assert_eq!(failure(&check(&home, VALID)), expected);
}

#[test]
fn check_invalid_limits() {
    // A typo or invalid cap must not silently disable a requested limit.
    let home = setup();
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
            failure(&output).contains("invalid run/run.toml"),
            "{output:?}"
        );
    }
    let output = check(&home, &format!("{VALID}\n[limits]\nswap_gib = 0"));
    assert_eq!(
        failure(&output),
        "limits.swap_gib requires limits.memory_gib\n"
    );
}

#[test]
fn check_invalid_sandbox_inputs() {
    // Reject option-like images and references that escape their mount directory.
    let home = setup();
    for image in ["", "--privileged", "a b", r"a\u007f"] {
        let output = check(&home, &format!("image = \"{image}\"\n{VALID}"));
        assert!(failure(&output).contains("image must be"), "{output:?}");
    }
    for name in ["", "../project", "a,b", "docs/x"] {
        let output = check(&home, &format!("{VALID}\nreferences.'{name}' = '.'"));
        assert_eq!(
            failure(&output),
            format!(
                "invalid reference name {name:?}, use letters, digits, hyphens or underscores\n"
            )
        );
    }
    for (path, resolved) in [
        ("", ""),
        ("missing", "run/missing"),
        ("PROMPT.md", "run/PROMPT.md"),
    ] {
        let output = check(&home, &format!("{VALID}\nreferences.docs = '{path}'"));
        assert_eq!(
            failure(&output),
            format!("reference \"docs\" is not an accessible directory: {resolved}\n")
        );
    }
}

#[test]
fn check_legacy_manifest() {
    // A new manifest takes precedence even when it contains an error.
    let home = setup();
    fs::write(home.path().join("run/job.toml"), VALID).unwrap();
    assert!(run(&home, &["check", "run"]).status.success());
    assert!(failure(&check(&home, "agent = ")).contains("invalid run/run.toml"));
}
