//! Test manifest parsing, path resolution and validation errors.

use super::*;
use std::os::unix::fs::symlink;
use tempfile::TempDir;

const VALID: &str = "agent = 'claude'\n[workspace]\npath = 'project'";

#[test]
fn check_requires_run_manifest() {
    let task_fixture = create_task_fixture();
    let task_dir = task_fixture.path();
    fs::write(task_dir.join("job.toml"), VALID).unwrap();
    assert!(matches!(
        Config::load(task_dir),
        Err(ConfigError::Read { path, source })
            if path == task_dir.join("run.toml") && source.kind() == io::ErrorKind::NotFound
    ));
}

#[test]
fn check_truncated_manifest() {
    let task_fixture = create_task_fixture();
    assert_parse_error(task_fixture.path(), "agent = ", "expected literal string");
}

#[test]
fn check_missing_manifest_fields() {
    let task_fixture = create_task_fixture();
    assert_parse_error(
        task_fixture.path(),
        "workspace.path = '.'",
        "missing field `agent`",
    );
}

#[test]
fn check_unknown_manifest_fields() {
    let task_fixture = create_task_fixture();
    for manifest in [
        format!("extra = true\n{VALID}"),
        format!("{VALID}\nextra = true"),
        format!("{VALID}\n[limits]\nextra = 1"),
        format!("{VALID}\n[devices]\nextra = true"),
        format!("{VALID}\n[recovery]\nattempts = 1\ntimeout_seconds = 5\nextra = true"),
    ] {
        assert_parse_error(task_fixture.path(), &manifest, "unknown field `extra`");
    }
}

#[test]
fn check_memory_that_cannot_boot() {
    let task_fixture = create_task_fixture();
    let task_dir = task_fixture.path();
    let error = manifest_error(task_dir, &format!("{VALID}\n[limits]\nmemory_gib = 2"));
    assert_eq!(
        error.to_string(),
        "limits.memory_gib = 2 cannot boot: QEMU's microvm machine loads the initramfs over \
         its ACPI tables at exactly 2 GiB; use 1 or 3 or more"
    );
    for memory in [1, 3] {
        let manifest = format!("{VALID}\n[limits]\nmemory_gib = {memory}");
        assert!(check_manifest(task_dir, &manifest).is_ok(), "{memory}");
    }
}

#[test]
fn check_invalid_limits() {
    let task_fixture = create_task_fixture();
    let task_dir = task_fixture.path();
    for limits in [
        "cpus = 0",
        "cpus = 1.5",
        "pids = 0",
        "memory_gib = 0",
        "memory_gib = 1\nswap_gib = -1",
        "disk_gib = 0",
        "disk_gib = 65536",
    ] {
        let error = manifest_error(task_dir, &format!("{VALID}\n[limits]\n{limits}"));
        assert!(
            matches!(error, ConfigError::Parse { .. }),
            "{limits:?}: {error}"
        );
    }
}

#[test]
fn check_invalid_recovery_bounds() {
    let task_fixture = create_task_fixture();
    for (attempts, timeout) in [(0, 5), (1, 0)] {
        let manifest =
            format!("{VALID}\n[recovery]\nattempts = {attempts}\ntimeout_seconds = {timeout}");
        let error = manifest_error(task_fixture.path(), &manifest);
        assert!(
            matches!(error, ConfigError::Parse { .. }),
            "{manifest:?}: {error}"
        );
    }
}

#[test]
fn check_partial_recovery_keeps_defaults() {
    let task_fixture = create_task_fixture();
    let defaults = Recovery::default();
    for (recovery, attempts, timeout, resume_session) in [
        (
            "",
            defaults.attempts.get(),
            defaults.timeout_seconds.get(),
            true,
        ),
        ("attempts = 3", 3, defaults.timeout_seconds.get(), true),
        ("timeout_seconds = 9", defaults.attempts.get(), 9, true),
        ("attempts = 3\ntimeout_seconds = 9", 3, 9, true),
        (
            "resume_session = false",
            defaults.attempts.get(),
            defaults.timeout_seconds.get(),
            false,
        ),
    ] {
        let manifest = format!("{VALID}\n[recovery]\n{recovery}");
        let config = check_manifest(task_fixture.path(), &manifest).unwrap();
        assert_eq!(
            (
                config.recovery.attempts.get(),
                config.recovery.timeout_seconds.get(),
                config.recovery.resume_session
            ),
            (attempts, timeout, resume_session),
            "{recovery:?}"
        );
    }
}

#[test]
fn check_unknown_agent() {
    let task_fixture = create_task_fixture();
    let error = manifest_error(task_fixture.path(), "agent = 'other'\nworkspace.path = '.'");
    assert_eq!(
        error.to_string(),
        "expected agent to be 'claude' or 'codex', got \"other\""
    );
}

#[test]
fn check_swap_without_memory() {
    let task_fixture = create_task_fixture();
    let error = manifest_error(
        task_fixture.path(),
        &format!("{VALID}\n[limits]\nswap_gib = 0"),
    );
    assert!(matches!(error, ConfigError::SwapWithoutMemory));
}

#[test]
fn check_invalid_model_names() {
    let task_fixture = create_task_fixture();
    for model in ["", "--help", "a b", r"a\u007f"] {
        let error = manifest_error(
            task_fixture.path(),
            &format!("model = \"{model}\"\n{VALID}"),
        );
        assert!(matches!(error, ConfigError::Model), "{model:?}: {error}");
    }
}

#[test]
fn check_invalid_effort_names() {
    let task_fixture = create_task_fixture();
    for effort in ["", "High", "a b", "--help"] {
        let error = manifest_error(
            task_fixture.path(),
            &format!("effort = '{effort}'\n{VALID}"),
        );
        assert!(matches!(error, ConfigError::Effort), "{effort:?}: {error}");
    }
}

#[test]
fn check_invalid_reference_names() {
    let task_fixture = create_task_fixture();
    for name in ["", "../project", "a,b", "docs/x"] {
        let error = manifest_error(
            task_fixture.path(),
            &format!("{VALID}\nreferences.'{name}' = '.'"),
        );
        assert!(
            matches!(&error, ConfigError::Name(found) if found == name),
            "{name:?}: {error}"
        );
    }
}

#[test]
fn check_invalid_reference_paths() {
    let task_fixture = create_task_fixture();
    let task_dir = task_fixture.path();
    for (path, expected) in [
        ("", PathBuf::new()),
        ("missing", task_dir.join("missing")),
        ("PROMPT.md", task_dir.join("PROMPT.md")),
    ] {
        let error = manifest_error(task_dir, &format!("{VALID}\nreferences.docs = '{path}'"));
        assert!(
            matches!(&error, ConfigError::Reference(name, found) if name == "docs" && found == &expected),
            "{path:?}: {error}"
        );
    }
}

#[test]
fn check_reference_on_guest_system_path() {
    let task_fixture = create_task_fixture();
    for path in ["/etc", "/usr/share", "/var/tmp"] {
        let error = manifest_error(
            task_fixture.path(),
            &format!("{VALID}\nreferences.tools = {{ path = '{path}', host_path = true }}"),
        );
        assert_eq!(
            error.to_string(),
            format!("reference \"tools\" at {path} would hide a guest system directory"),
            "{path}"
        );
    }
}

#[test]
fn check_malformed_reference() {
    let task_fixture = create_task_fixture();
    for reference in [
        "{ path = 'project', hostpath = true }",
        "{ host_path = true }",
        "{ path = 'project', host_path = 'yes' }",
        "1",
    ] {
        assert_parse_error(
            task_fixture.path(),
            &format!("agent = 'claude'\nworkspace.references.docs = {reference}"),
            "a path or a table with path and host_path",
        );
    }
}

#[test]
fn check_reference_host_path_option() {
    let task_fixture = create_task_fixture();
    for (reference, host_path) in [
        ("'/etc'", false),
        ("{ path = '/etc' }", false),
        ("{ path = 'project', host_path = false }", false),
        ("{ path = 'project', host_path = true }", true),
    ] {
        let manifest = format!("agent = 'claude'\nworkspace.references.docs = {reference}");
        let config = check_manifest(task_fixture.path(), &manifest).unwrap();
        assert_eq!(
            config.workspace.references[0].host_path, host_path,
            "{reference}"
        );
    }
}

#[test]
fn check_relative_workspace_path() {
    let task_fixture = create_task_fixture();
    let task_dir = task_fixture.path();
    assert_eq!(
        check_manifest(task_dir, VALID)
            .unwrap()
            .workspace
            .directory
            .unwrap(),
        task_dir.join("project")
    );
}

#[test]
fn check_absolute_workspace_path() {
    let task_fixture = create_task_fixture();
    let project = task_fixture.path().join("project");
    let absolute = format!("agent = 'claude'\nworkspace.path = '{}'", project.display());
    assert_eq!(
        check_manifest(task_fixture.path(), &absolute)
            .unwrap()
            .workspace
            .directory
            .unwrap(),
        project
    );
}

#[test]
fn check_empty_workspace_path() {
    let task_fixture = create_task_fixture();
    let error = manifest_error(task_fixture.path(), "agent = 'codex'\nworkspace.path = ''");
    assert!(matches!(error, ConfigError::EmptyPath));
}

#[test]
fn check_workspace_is_not_a_directory() {
    let task_fixture = create_task_fixture();
    let task_dir = task_fixture.path();
    for path in ["absent", "PROMPT.md"] {
        let error = manifest_error(task_dir, &VALID.replace("project", path));
        assert!(
            matches!(&error, ConfigError::Workspace(found) if found == &task_dir.join(path)),
            "{path:?}: {error}"
        );
    }
}

#[test]
fn check_missing_prompt() {
    let task_fixture = create_task_fixture();
    let prompt = task_fixture.path().join("PROMPT.md");
    fs::remove_file(&prompt).unwrap();
    assert!(
        matches!(manifest_error(task_fixture.path(), VALID), ConfigError::Prompt(found) if found == prompt)
    );
}

#[test]
fn check_prompt_is_a_directory() {
    let task_fixture = create_task_fixture();
    let prompt = task_fixture.path().join("PROMPT.md");
    fs::remove_file(&prompt).unwrap();
    fs::create_dir(&prompt).unwrap();
    assert!(
        matches!(manifest_error(task_fixture.path(), VALID), ConfigError::Prompt(found) if found == prompt)
    );
}

#[test]
fn check_output_inside_workspace() {
    let task_fixture = create_task_fixture();
    let error = manifest_error(task_fixture.path(), &VALID.replace("project", "."));
    assert!(matches!(error, ConfigError::Output));
}

#[test]
fn check_output_is_symlink() {
    let task_fixture = create_task_fixture();
    symlink("project", task_fixture.path().join("out")).unwrap();
    assert!(matches!(
        manifest_error(task_fixture.path(), VALID),
        ConfigError::Output
    ));
}

#[test]
fn check_output_is_file() {
    let task_fixture = create_task_fixture();
    fs::write(task_fixture.path().join("out"), "").unwrap();
    assert!(matches!(
        manifest_error(task_fixture.path(), VALID),
        ConfigError::Output
    ));
}

#[test]
fn check_reference_inside_output() {
    let task_fixture = create_task_fixture();
    fs::create_dir_all(task_fixture.path().join("out/docs")).unwrap();
    let error = manifest_error(
        task_fixture.path(),
        &format!("{VALID}\nreferences.docs = 'out/docs'"),
    );
    assert!(matches!(error, ConfigError::Output));
}

#[test]
fn check_prompt_symlink_into_output() {
    let task_fixture = create_task_fixture();
    let prompt = task_fixture.path().join("PROMPT.md");
    fs::create_dir(task_fixture.path().join("out")).unwrap();
    fs::rename(&prompt, task_fixture.path().join("out/task.md")).unwrap();
    symlink("out/task.md", prompt).unwrap();
    assert!(matches!(
        manifest_error(task_fixture.path(), VALID),
        ConfigError::Output
    ));
}

#[test]
fn resolve_manifest_path_handles_tilde_prefixed_directory_name() {
    let task_dir = Path::new("/run");
    assert_eq!(
        resolve_manifest_path(task_dir, Path::new("~cache/project")).unwrap(),
        task_dir.join("~cache/project")
    );
}

fn assert_parse_error(task_dir: &Path, manifest: &str, reason: &str) {
    let error = manifest_error(task_dir, manifest);
    assert!(
        matches!(&error, ConfigError::Parse { path, .. } if path == &task_dir.join("run.toml")),
        "{manifest:?}: {error}"
    );
    assert!(error.to_string().contains(reason), "{manifest:?}: {error}");
}

fn manifest_error(task_dir: &Path, manifest: &str) -> ConfigError {
    check_manifest(task_dir, manifest)
        .err()
        .expect("the test manifest must be rejected")
}

fn check_manifest(task_dir: &Path, manifest: &str) -> Result<Config, ConfigError> {
    fs::write(task_dir.join("run.toml"), manifest).unwrap();
    Config::load(task_dir)
}

fn create_task_fixture() -> TempDir {
    let task_dir = tempfile::tempdir().unwrap();
    fs::create_dir(task_dir.path().join("project")).unwrap();
    fs::write(task_dir.path().join("PROMPT.md"), "Run the tests.").unwrap();
    task_dir
}
