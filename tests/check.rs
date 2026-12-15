//! Exercise the check command from outside the job directory.

use std::fs;
use std::process::{Command, Output};

use tempfile::TempDir;

const VALID: &str = "agent = 'claude'\n[workspace]\npath = 'project'";

fn run(home: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agentbox"))
        .current_dir(home.path())
        .env("HOME", home.path())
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
    ] {
        let output = run(&home, args);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(output.stderr, b"usage: agentbox check <job-directory>\n");
    }
}
