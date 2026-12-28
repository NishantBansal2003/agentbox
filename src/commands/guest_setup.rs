//! Prepare the guest filesystem, then replace this process with the target.

use super::CommandError;
use crate::agent::{REMOVE_ENV, SET_ENV};
use crate::guest::{
    self, CONTROL, HOME, OUT, PROJECT, PROMPT, REFS, SOURCE, Setup, WORKSPACE, Workspace,
};
use clap::Args;
use fs_err as fs;
use fs_err::os::unix::fs::symlink;
use std::env;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Internal arguments supplied by the host in one SDK call.
#[derive(Debug, Args)]
pub struct GuestSetupArgs {
    request: String,
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

/// Failures before the guest target can run.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("invalid guest setup request")]
    Invalid,
    /// Prevent accidental setup on the host.
    #[error("guest setup must run from {}", guest::binary())]
    OutsideGuest,
    /// Private directories and staging areas need custom creation options.
    #[error("cannot create {0} at {1}: {2}")]
    Directory(&'static str, PathBuf, #[source] io::Error),
    #[error("cannot prepare guest workspace: {0}")]
    Workspace(#[from] io::Error),
    /// Preserve a failing utility's exit code and inherited diagnostics.
    #[error("guest setup utility exited with status {0}")]
    Status(u8),
}

impl GuestSetupArgs {
    /// Validate the whole request before making any guest changes.
    pub fn execute(self) -> Result<u8, CommandError> {
        let setup: Setup = serde_json::from_str(&self.request).map_err(|_| SetupError::Invalid)?;
        let Some((program, args)) = self.command.split_first() else {
            return Err(SetupError::Invalid.into());
        };
        if env::current_exe().ok().as_deref() != Some(Path::new(&guest::binary())) {
            return Err(SetupError::OutsideGuest.into());
        }
        let mut command = Command::new(program);
        command.args(args);
        match prepare(Path::new("/"), setup, &mut command) {
            Ok(()) => Ok(replace(&mut command)),
            Err(SetupError::Status(code)) => Ok(code),
            Err(error) => Err(error.into()),
        }
    }
}

/// Set the home and working directory after preparing any required shares.
fn prepare(root: &Path, setup: Setup, command: &mut Command) -> Result<(), SetupError> {
    let original = env::current_dir()?;
    let home = guest_path(root, HOME);
    let (cwd, previous) = match setup {
        Setup::Login => {
            for key in REMOVE_ENV {
                command.env_remove(key);
            }
            command.envs(SET_ENV);
            set_home(command, &home)?;
            (root.join("tmp"), original)
        }
        Setup::Task {
            workspace,
            background,
            binds,
        } => {
            for (name, path) in binds {
                fs::create_dir_all(&path)?;
                run(Command::new("/usr/bin/mount")
                    .args(["--bind", &format!("{REFS}/{name}")])
                    .arg(path))?;
            }
            let (project, base) = match workspace {
                Workspace::Host => (guest_path(root, PROJECT), original),
                Workspace::Temporary => project_in(root, "tmp")?,
                Workspace::Persistent => project_in(root, "var/lib/agentbox")?,
            };
            if background {
                set_home(command, &home)?;
                background_links(root, &project)?;
                (guest_path(root, WORKSPACE).join("project"), project)
            } else {
                (project, base)
            }
        }
    };
    command
        .current_dir(&cwd)
        .env("PWD", &cwd)
        .env("OLDPWD", previous);
    Ok(())
}

/// Create the private subscription directory or reuse an existing login.
fn set_home(command: &mut Command, home: &Path) -> Result<(), SetupError> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)
        .map_err(|e| SetupError::Directory("home", home.into(), e))?;
    command.env("HOME", home);
    Ok(())
}

/// Resolve an absolute guest path under the real or test root.
fn guest_path(root: &Path, path: &str) -> PathBuf {
    root.join(path.trim_start_matches('/'))
}

/// Return the project and its parent, propagating staging failures.
fn project_in(root: &Path, base: &str) -> Result<(PathBuf, PathBuf), SetupError> {
    let base = root.join(base);
    let project = seed(&base, &guest_path(root, SOURCE))?;
    Ok((project, base))
}

/// Publish a complete project once. Dropping the staging directory cleans
/// up partial copies on utility or rename failure.
fn seed(base: &Path, source: &Path) -> Result<PathBuf, SetupError> {
    let project = base.join("project");
    if project.is_dir() {
        return Ok(project);
    }
    fs::create_dir_all(base)?;
    let staging = tempfile::Builder::new()
        .prefix(".project.")
        .tempdir_in(base)
        .map_err(|e| SetupError::Directory("staging directory", base.into(), e))?;
    if source.is_dir() {
        run(Command::new("/usr/bin/cp")
            .arg("-RP")
            .arg(source.join("."))
            .arg(staging.path()))?;
    }
    fs::rename(staging.path(), &project)?;
    Ok(project)
}

/// Keep the stable paths used by prompts and checkpoints.
fn background_links(root: &Path, project: &Path) -> io::Result<()> {
    let references = guest_path(root, REFS);
    let workspace = guest_path(root, WORKSPACE);
    for path in [&workspace, &workspace.join("scratch")] {
        if let Err(error) = fs::create_dir(path)
            && (error.kind() != io::ErrorKind::AlreadyExists
                || !fs::symlink_metadata(path)?.is_dir())
        {
            return Err(error);
        }
    }
    link(&guest_path(root, OUT), &workspace.join("out"))?;
    link(project, &workspace.join("project"))?;
    // Gondolin can already expose the references in a real directory.
    let refs = root.join("refs");
    if references.is_dir() && !refs.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        link(&references, &refs)?;
    }
    link(&guest_path(root, CONTROL).join(PROMPT), &root.join(PROMPT))
}

/// Replace the link itself without following a previous target.
fn link(target: &Path, path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    symlink(target, path)
}

/// Propagate utility failures without capturing their output.
fn run(command: &mut Command) -> Result<(), SetupError> {
    let status = command.status()?;
    if status.success() {
        return Ok(());
    }
    Err(SetupError::Status(crate::vm::exit_code(status)))
}

/// On success the target inherits the terminal, file descriptors and PID.
/// Only a failed exec returns here.
fn replace(command: &mut Command) -> u8 {
    let error = command.exec();
    log::error!(
        "cannot run {}: {error}",
        command.get_program().to_string_lossy()
    );
    if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn prepare_subscription_home() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = Command::new("codex");
        prepare(dir.path(), Setup::Login, &mut command).unwrap();
        let home = dir.path().join("var/lib/agentbox/auth");
        assert_eq!(home.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        assert_eq!(env[std::ffi::OsStr::new("HOME")], Some(home.as_os_str()));
        for key in [
            "OPENAI_API_KEY",
            "CODEX_ACCESS_TOKEN",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert_eq!(env[std::ffi::OsStr::new(key)], None, "{key}");
        }
        for key in REMOVE_ENV {
            assert_eq!(env[std::ffi::OsStr::new(key)], None, "{key}");
        }
        for (key, value) in [
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
        ] {
            assert_eq!(env[std::ffi::OsStr::new(key)], Some(value.as_ref()));
        }
        assert_eq!(command.get_current_dir().unwrap(), dir.path().join("tmp"));
        assert!(!dir.path().join("workspace").exists());
    }

    #[test]
    fn prepare_rejects_an_obstructed_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("var/lib/agentbox/auth");
        fs::create_dir_all(home.parent().unwrap()).unwrap();
        fs::write(&home, "").unwrap();
        let error = prepare(dir.path(), Setup::Login, &mut Command::new("agent")).unwrap_err();
        assert!(matches!(error, SetupError::Directory("home", path, source)
            if path == home && source.kind() == io::ErrorKind::AlreadyExists));
    }

    #[test]
    fn prepare_workspace_paths() {
        for (workspace, background, project) in [
            (Workspace::Temporary, false, "tmp/project"),
            (Workspace::Host, false, "data/project"),
            (Workspace::Host, true, "data/project"),
            (Workspace::Persistent, false, "var/lib/agentbox/project"),
            (Workspace::Persistent, true, "var/lib/agentbox/project"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            fs::create_dir_all(root.join("data/project")).unwrap();
            let mut command = Command::new("agent");
            let setup = Setup::Task {
                workspace,
                background,
                binds: vec![],
            };
            prepare(root, setup, &mut command).unwrap();
            let cwd = root.join(if background {
                "workspace/project"
            } else {
                project
            });
            assert_eq!(command.get_current_dir().unwrap(), cwd);
            let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
            assert_eq!(env[std::ffi::OsStr::new("PWD")], Some(cwd.as_os_str()));
            assert_eq!(env.contains_key(std::ffi::OsStr::new("HOME")), background);
            if !background {
                assert!(cwd.is_dir());
                assert!(!root.join("workspace").exists());
                continue;
            }
            assert_eq!(fs::read_link(cwd).unwrap(), root.join(project));
            for (name, source) in [
                ("workspace/out", "data/out"),
                ("PROMPT.md", "data/control/PROMPT.md"),
            ] {
                assert_eq!(fs::read_link(root.join(name)).unwrap(), root.join(source));
            }
        }
    }

    #[test]
    fn background_links_only_links_mounted_references() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = root.join("data/project");
        let refs = root.join("refs");
        background_links(root, &project).unwrap();
        assert_eq!(
            refs.symlink_metadata().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        let share = root.join("data/refs");
        fs::create_dir_all(&share).unwrap();
        background_links(root, &project).unwrap();
        assert_eq!(fs::read_link(refs).unwrap(), share);
    }

    #[test]
    fn background_links_preserves_scratch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = root.join("data/project");
        let scratch = root.join("workspace/scratch");
        background_links(root, &project).unwrap();
        assert!(scratch.symlink_metadata().unwrap().is_dir());
        fs::write(scratch.join("notes"), "unfinished").unwrap();
        background_links(root, &project).unwrap();
        assert_eq!(fs::read(scratch.join("notes")).unwrap(), b"unfinished");
    }

    #[test]
    fn background_links_rejects_redirected_or_obstructed_scratch() {
        for path in ["workspace", "workspace/scratch"] {
            for link in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                let entry = root.join(path);
                fs::create_dir_all(entry.parent().unwrap()).unwrap();
                if link {
                    symlink(root, &entry).unwrap();
                } else {
                    fs::write(&entry, "keep").unwrap();
                }
                let error = background_links(root, &root.join("data/project")).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{path} {link}");
            }
        }
    }

    #[test]
    fn background_links_preserves_gondolin_references() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("data/refs")).unwrap();
        fs::create_dir_all(root.join("refs/docs")).unwrap();
        fs::write(root.join("refs/docs/value"), "reference").unwrap();
        for _ in 0..2 {
            background_links(root, &root.join("data/project")).unwrap();
            assert!(fs::symlink_metadata(root.join("refs")).unwrap().is_dir());
            assert_eq!(
                fs::read(root.join("refs/docs/value")).unwrap(),
                b"reference"
            );
        }
    }

    #[test]
    fn seed_preserves_symlinks_and_private_edits() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("private");
        let source = dir.path().join("user's files");
        fs::create_dir(&source).unwrap();
        fs::write(source.join(".file"), "original").unwrap();
        symlink(".file", source.join("link")).unwrap();
        let project = seed(&base, &source).unwrap();
        assert_eq!(
            fs::read_link(project.join("link")).unwrap(),
            Path::new(".file")
        );
        assert_eq!(fs::read(project.join(".file")).unwrap(), b"original");
        fs::write(project.join(".file"), "private").unwrap();
        assert_eq!(seed(&base, &source).unwrap(), project);
        assert_eq!(fs::read(project.join(".file")).unwrap(), b"private");
        assert_eq!(fs::read(source.join(".file")).unwrap(), b"original");
    }

    #[test]
    fn seed_removes_staging_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        fs::write(&project, "obstruction").unwrap();
        assert!(matches!(
            seed(dir.path(), &project),
            Err(SetupError::Workspace(_))
        ));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(fs::read(project).unwrap(), b"obstruction");
    }

    #[test]
    fn background_links_rejects_obstructing_directories() {
        for path in ["workspace/out", "workspace/project", "PROMPT.md"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let obstruction = root.join(path);
            fs::create_dir_all(&obstruction).unwrap();
            let error = background_links(root, &root.join("data/project")).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::IsADirectory, "{path}");
            assert_eq!(fs::read_dir(obstruction).unwrap().count(), 0, "{path}");
        }
    }

    #[test]
    fn run_propagates_utility_failure() {
        assert!(matches!(
            run(&mut Command::new("/usr/bin/false")),
            Err(SetupError::Status(1))
        ));
    }

    #[test]
    fn replace_reports_missing_and_unexecutable_targets() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(replace(&mut Command::new(dir.path().join("missing"))), 127);
        assert_eq!(replace(&mut Command::new(dir.path())), 126);
    }
}
