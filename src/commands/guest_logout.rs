//! Run one provider's logout without exposing its output to the host.

use super::CommandError;
use crate::agent::Agent;
use crate::guest::{self, HOME, LogoutOutcome};
use crate::vm::{GondolinError, exit_code};
use clap::Args;
use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::process::Stdio;

/// Provider selected by the host for this invocation.
#[derive(Debug, Args)]
pub struct GuestLogoutArgs {
    provider: Agent,
}

impl GuestLogoutArgs {
    /// Report only the credential check and process status.
    /// Reject calls outside guest setup.
    pub fn execute(self) -> Result<(), CommandError> {
        if !in_guest(
            env::current_exe().ok().as_deref(),
            env::var_os("HOME").as_deref(),
        ) {
            return Err(GondolinError::OutsideGuest.into());
        }
        let provider = self.provider;
        let outcome = match present(Path::new(HOME), provider) {
            Ok(false) => LogoutOutcome::Absent,
            Err(_) => LogoutOutcome::InvalidStore,
            Ok(true) => provider
                .command()
                .args(provider.logout_args())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_or(LogoutOutcome::Unavailable, |status| {
                    LogoutOutcome::Exit(exit_code(status))
                }),
        };
        let report =
            serde_json::to_vec(&outcome).expect("logout outcomes are names or numeric exit codes");
        io::stdout()
            .write_all(&report)
            .map_err(GondolinError::Stdout)?;
        Ok(())
    }
}

fn in_guest(binary: Option<&Path>, home: Option<&std::ffi::OsStr>) -> bool {
    binary == Some(Path::new(&guest::binary())) && home == Some(HOME.as_ref())
}

/// Check metadata only. Reject links and unexpected file types.
fn present(home: &Path, agent: Agent) -> io::Result<bool> {
    let (dir, file) = match agent {
        Agent::Claude => (".claude", ".credentials.json"),
        Agent::Codex => (".codex", "auth.json"),
    };
    let dir = home.join(dir);
    for (path, directory) in [
        (home, true),
        (dir.as_path(), true),
        (dir.join(file).as_path(), false),
    ] {
        let metadata = match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            result => result?,
        };
        let valid = if directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        if !valid {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn in_guest_requires_binary_and_home() {
        let binary = Some(Path::new("/data/control/agentbox"));
        let home = Some("/var/lib/agentbox/auth".as_ref());
        assert!(in_guest(binary, home));
        assert!(!in_guest(binary, None));
        assert!(!in_guest(None, home));
        assert!(!in_guest(Some(Path::new("/usr/bin/agentbox")), home));
        assert!(!in_guest(binary, Some("/tmp".as_ref())));
    }

    #[test]
    fn logout_args_select_the_provider_store() {
        assert_eq!(Agent::Claude.logout_args(), ["auth", "logout"]);
        assert_eq!(
            Agent::Codex.logout_args(),
            ["logout", "-c", "cli_auth_credentials_store=file"]
        );
    }

    #[test]
    fn present_checks_each_credential_store() {
        for (agent, dir, file) in [
            (Agent::Claude, ".claude", ".credentials.json"),
            (Agent::Codex, ".codex", "auth.json"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let store = home.join(dir);
            let path = store.join(file);
            assert!(!present(home, agent).unwrap(), "{agent:?}");
            fs::create_dir(&store).unwrap();
            assert!(!present(home, agent).unwrap(), "{agent:?}");
            fs::write(&path, "").unwrap();
            assert!(present(home, agent).unwrap(), "{agent:?}");
        }
    }

    #[test]
    fn present_rejects_links_at_every_level() {
        for entry in ["home", "home/.codex", "home/.codex/auth.json"] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            fs::create_dir_all(home.join(".codex")).unwrap();
            fs::write(home.join(".codex/auth.json"), "").unwrap();
            let path = dir.path().join(entry);
            let saved = dir.path().join("saved");
            fs::rename(&path, &saved).unwrap();
            symlink(saved, path).unwrap();
            assert_eq!(
                present(&home, Agent::Codex).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{entry}"
            );
        }
    }

    #[test]
    fn present_rejects_a_broken_link_or_directory_as_credentials() {
        for (agent, file) in [
            (Agent::Claude, ".claude/.credentials.json"),
            (Agent::Codex, ".codex/auth.json"),
        ] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink("missing", &path).unwrap();
            assert_eq!(
                present(home.path(), agent).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{agent:?}"
            );
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            assert_eq!(
                present(home.path(), agent).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{agent:?}"
            );
        }
    }

    #[test]
    fn present_propagates_metadata_errors() {
        let dir = tempfile::tempdir().unwrap();
        let long_path = dir.path().join("x".repeat(256));
        for agent in [Agent::Claude, Agent::Codex] {
            assert_eq!(
                present(&long_path, agent).unwrap_err().raw_os_error(),
                Some(rustix::io::Errno::NAMETOOLONG.raw_os_error()),
                "{agent:?}"
            );
        }
    }
}
