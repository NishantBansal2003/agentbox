//! Job configuration and workspace validation.

use std::fs;

use super::{VALID, check, failure, job, run};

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
