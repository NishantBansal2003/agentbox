//! Run one provider's logout without exposing its output to the host.

use super::CommandError;
use crate::agent::Agent;
use crate::guest::{BINARY, HOME, LogoutOutcome};
use crate::vm::{GondolinError, exit_code};
use clap::Args;
use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::process::Stdio;

/// Provider selected by the host for this invocation.
#[derive(Debug, Args)]
pub struct GuestLogoutArgs {
    provider: String,
}

impl GuestLogoutArgs {
    /// Report only the credential check and process status.
    ///
    /// # Errors
    ///
    /// Reject calls outside guest setup and invalid provider names.
    pub fn execute(self) -> Result<(), CommandError> {
        if !in_guest(
            env::current_exe().ok().as_deref(),
            env::var_os("HOME").as_deref(),
        ) {
            return Err(GondolinError::OutsideGuest.into());
        }
        let provider = Agent::parse(&self.provider).ok_or(GondolinError::UnknownProvider)?;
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
    binary == Some(Path::new(BINARY)) && home == Some(HOME.as_ref())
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
        let binary = Some(Path::new(BINARY));
        let home = Some(HOME.as_ref());
        assert!(in_guest(binary, home));
        assert!(!in_guest(binary, None));
        assert!(!in_guest(None, home));
    }

    #[test]
    fn present_checks_each_store_without_following_links() {
        for (agent, dir, file, args) in [
            (
                Agent::Claude,
                ".claude",
                ".credentials.json",
                &["auth", "logout"][..],
            ),
            (
                Agent::Codex,
                ".codex",
                "auth.json",
                &["logout", "-c", "cli_auth_credentials_store=file"][..],
            ),
        ] {
            assert_eq!(agent.logout_args(), args, "{agent}");
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let store = home.join(dir);
            let path = store.join(file);
            assert!(!present(home, agent).unwrap(), "{agent}");
            fs::create_dir(&store).unwrap();
            assert!(!present(home, agent).unwrap(), "{agent}");
            fs::write(&path, "").unwrap();
            assert!(present(home, agent).unwrap(), "{agent}");
            fs::remove_file(&path).unwrap();
            symlink(home.join("missing"), &path).unwrap();
            assert_eq!(
                present(home, agent).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{agent}"
            );
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            assert!(present(home, agent).is_err(), "{agent}");
            assert!(
                present(&path.join("x".repeat(256)), agent).is_err(),
                "{agent}"
            );
        }
    }
}
