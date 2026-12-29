//! Persist a provider session and pending quota reset between invocations.

use super::events::SupervisorEvent;
use fs_err as fs;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use uuid::Uuid;

/// Session and quota state that survives restarts of one run and provider.
pub struct Checkpoint {
    /// Guest path replaced atomically when the session or deadline changes.
    path: PathBuf,
    /// In-memory contents of the saved checkpoint.
    fields: CheckpointFields,
}

/// The saved checkpoint. A missing or invalid file starts empty.
#[derive(Default, Deserialize, Serialize, PartialEq, Eq, Debug)]
struct CheckpointFields {
    /// Provider conversation ID as reported in the JSON log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<Uuid>,
    /// Earliest time to start the next turn, in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reset: Option<u64>,
}

impl Checkpoint {
    /// Load saved state or start empty if the checkpoint is missing or invalid.
    pub fn load(path: PathBuf) -> io::Result<Self> {
        let fields = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => CheckpointFields::default(),
            Err(error) => return Err(error),
        };
        Ok(Self { path, fields })
    }

    /// Wait out a saved quota deadline before starting a turn.
    pub fn wait_for_reset(
        &mut self,
        now: u64,
        sleep: &mut impl FnMut(u64),
        output: &mut impl Write,
    ) -> io::Result<()> {
        let Some(until) = self.fields.reset else {
            return Ok(());
        };
        if until > now {
            SupervisorEvent::WaitingForLimit { until }.write(output)?;
            sleep(until - now);
        }
        // Clear the deadline only after the wait, so a restart during the
        // sleep still honors it.
        self.set_reset(None)
    }

    /// Persist the retry deadline in Unix seconds, or clear it with `None`.
    pub fn set_reset(&mut self, reset: Option<u64>) -> io::Result<()> {
        self.fields.reset = reset;
        self.save()
    }

    /// Save a conversation ID only when the provider reports a new value.
    pub fn record_session(&mut self, session: Option<Uuid>) -> io::Result<()> {
        if session.is_none() || session == self.fields.session {
            return Ok(());
        }
        self.fields.session = session;
        self.save()
    }

    /// Return the saved provider session ID.
    pub fn session_id(&self) -> Option<Uuid> {
        self.fields.session
    }

    /// Replace the checkpoint atomically so an interrupted write preserves the
    /// previous state.
    fn save(&self) -> io::Result<()> {
        let checkpoint_dir = self.path.parent().unwrap_or(Path::new("."));
        let mut temp = NamedTempFile::new_in(checkpoint_dir)?;
        serde_json::to_writer(&mut temp, &self.fields)?;
        temp.persist(&self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_for_reset_at_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut checkpoint = Checkpoint::load(path.clone()).unwrap();
        checkpoint.set_reset(Some(1000)).unwrap();
        let mut output = Vec::new();
        checkpoint
            .wait_for_reset(1000, &mut |_| panic!("unexpected sleep"), &mut output)
            .unwrap();
        assert_eq!(output, b"");
        assert_eq!(fs::read_to_string(path).unwrap(), "{}");
    }

    #[test]
    fn wait_for_reset_emits_quota_status_before_sleep() {
        let dir = tempfile::tempdir().unwrap();
        let checkpoint_path = dir.path().join("state.json");
        let mut checkpoint = Checkpoint::load(checkpoint_path.clone()).unwrap();
        checkpoint.set_reset(Some(1200)).unwrap();
        let log = dir.path().join("events");
        let mut output = fs::File::create(&log).unwrap();
        let mut waits = Vec::new();
        checkpoint
            .wait_for_reset(
                1000,
                &mut |wait| {
                    waits.push(wait);
                    assert_eq!(
                        fs::read(&log).unwrap(),
                        b"{\"agentbox\":\"waiting_for_limit\",\"until\":1200}\n"
                    );
                    assert_eq!(fs::read(&checkpoint_path).unwrap(), br#"{"reset":1200}"#);
                },
                &mut output,
            )
            .unwrap();
        assert_eq!(waits, [200]);
        assert_eq!(fs::read(checkpoint_path).unwrap(), b"{}");
    }

    #[test]
    fn wait_for_reset_preserves_deadline_on_notification_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut checkpoint = Checkpoint::load(path.clone()).unwrap();
        checkpoint.set_reset(Some(1200)).unwrap();
        let error = checkpoint
            .wait_for_reset(
                1000,
                &mut |_| panic!("unexpected sleep"),
                &mut io::Cursor::new([]),
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
        assert_eq!(fs::read(path).unwrap(), br#"{"reset":1200}"#);
    }

    #[test]
    fn load_propagates_errors_other_than_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let expected = fs::read(&path).unwrap_err().kind();
        assert_eq!(Checkpoint::load(path).err().unwrap().kind(), expected);
    }

    #[test]
    fn load_starts_empty_from_invalid_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        for state in [
            "",
            "[]",
            r#"{"session":"#,
            r#"{"session":42}"#,
            r#"{"reset":"soon"}"#,
        ] {
            fs::write(&path, state).unwrap();
            let checkpoint = Checkpoint::load(path.clone()).unwrap();
            assert_eq!(checkpoint.fields, CheckpointFields::default(), "{state:?}");
        }
    }

    #[test]
    fn record_session_keeps_session_when_none_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut checkpoint = Checkpoint::load(path.clone()).unwrap();
        checkpoint.record_session(Some(Uuid::nil())).unwrap();
        checkpoint.record_session(None).unwrap();
        let saved = Checkpoint::load(path).unwrap();
        assert_eq!(saved.session_id(), Some(Uuid::nil()));
    }

    #[test]
    fn record_session_skips_an_unchanged_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut checkpoint = Checkpoint::load(path.clone()).unwrap();
        checkpoint.record_session(Some(Uuid::nil())).unwrap();
        fs::remove_file(&path).unwrap();
        checkpoint.record_session(Some(Uuid::nil())).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn record_session_keeps_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, r#"{"reset":120}"#).unwrap();
        let mut checkpoint = Checkpoint::load(path.clone()).unwrap();
        checkpoint.record_session(Some(Uuid::nil())).unwrap();
        let saved: CheckpointFields = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(
            saved,
            CheckpointFields {
                session: Some(Uuid::nil()),
                reset: Some(120),
            }
        );
    }
}
