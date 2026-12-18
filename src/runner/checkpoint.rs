//! Persist a provider session and pending quota reset between invocations.

use super::events::SupervisorEvent;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::fs;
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

/// Known checkpoint fields and opaque fields retained across updates.
#[derive(Default, Deserialize, Serialize)]
#[serde(from = "BTreeMap<String, Box<RawValue>>")]
struct CheckpointFields {
    /// Provider conversation ID as reported in the JSON log.
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    /// Quota deadline or explicit clear marker.
    #[serde(skip_serializing_if = "Option::is_none")]
    reset: Option<SavedReset>,
    /// Original JSON for unknown keys and malformed known values.
    #[serde(flatten)]
    remaining: BTreeMap<String, Box<RawValue>>,
}

/// An explicit null clears a previously saved retry deadline.
#[derive(Deserialize, Serialize, PartialEq, Eq, Debug)]
#[serde(untagged)]
enum SavedReset {
    /// Earliest time to retry, in Unix seconds.
    Until(u64),
    /// JSON null recording that a previously saved deadline was cleared.
    Cleared,
}

impl Checkpoint {
    /// Load saved state or start empty if the checkpoint is missing or invalid.
    ///
    /// # Errors
    ///
    /// Returns an error if an existing checkpoint cannot be read.
    pub fn load(path: PathBuf) -> io::Result<Self> {
        let fields = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => CheckpointFields::default(),
            Err(error) => return Err(error),
        };
        Ok(Self { path, fields })
    }

    /// Wait out a saved quota deadline before starting a turn.
    ///
    /// # Errors
    ///
    /// Returns an error if reporting or clearing the deadline fails.
    pub fn wait_for_reset(
        &mut self,
        now: u64,
        sleep: &mut impl FnMut(u64),
        output: &mut impl Write,
    ) -> io::Result<()> {
        let Some(SavedReset::Until(until)) = self.fields.reset else {
            return Ok(());
        };
        if u32::try_from(until).is_err() {
            return Ok(());
        }
        if until > now {
            SupervisorEvent {
                agentbox: "waiting_for_limit",
                until: Some(until),
                ..SupervisorEvent::default()
            }
            .write(output)?;
            sleep(until - now);
        }
        // A restart during sleep still needs the deadline.
        self.set_reset(None)
    }

    /// Persist the retry deadline in Unix seconds, or clear it with `None`.
    ///
    /// # Errors
    ///
    /// Returns an error if the checkpoint cannot be saved.
    pub fn set_reset(&mut self, reset: Option<u64>) -> io::Result<()> {
        self.fields.remaining.remove("reset");
        self.fields.reset = Some(reset.map_or(SavedReset::Cleared, SavedReset::Until));
        self.save()
    }

    /// Save a conversation ID only when the provider reports a new value.
    ///
    /// # Errors
    ///
    /// Returns an error if the checkpoint cannot be saved.
    pub fn record_session(&mut self, session: Option<Uuid>) -> io::Result<()> {
        let Some(id) = session else { return Ok(()) };
        if self.session_id() == Some(id) {
            return Ok(());
        }
        self.fields.remaining.remove("session");
        self.fields.session = Some(id.to_string());
        self.save()
    }

    /// Return only a validated provider session ID.
    pub fn session_id(&self) -> Option<Uuid> {
        self.fields.session.as_deref()?.parse().ok()
    }

    /// Replace the checkpoint atomically so an interrupted write preserves the
    /// previous state.
    ///
    /// # Errors
    ///
    /// Returns an error if the volume cannot store the new state.
    fn save(&self) -> io::Result<()> {
        let checkpoint_dir = self.path.parent().unwrap_or(Path::new("."));
        let mut temp = NamedTempFile::new_in(checkpoint_dir)?;
        serde_json::to_writer(&mut temp, &self.fields)?;
        temp.persist(&self.path)?;
        Ok(())
    }
}

impl From<BTreeMap<String, Box<RawValue>>> for CheckpointFields {
    fn from(mut remaining: BTreeMap<String, Box<RawValue>>) -> Self {
        Self {
            session: take_field(&mut remaining, "session"),
            reset: take_field(&mut remaining, "reset"),
            remaining,
        }
    }
}

/// Parse a known field, retaining its original JSON if the type is invalid.
fn take_field<T: DeserializeOwned>(
    fields: &mut BTreeMap<String, Box<RawValue>>,
    name: &str,
) -> Option<T> {
    let field = serde_json::from_str(fields.get(name)?.get()).ok()?;
    fields.remove(name);
    Some(field)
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
        assert_eq!(fs::read_to_string(path).unwrap(), r#"{"reset":null}"#);
    }

    #[test]
    fn wait_for_reset_emits_quota_status_before_sleep() {
        let dir = tempfile::tempdir().unwrap();
        let mut checkpoint = Checkpoint::load(dir.path().join("state.json")).unwrap();
        checkpoint.set_reset(Some(1200)).unwrap();
        let mut output = Vec::new();
        checkpoint
            .wait_for_reset(1000, &mut |wait| assert_eq!(wait, 200), &mut output)
            .unwrap();
        assert_eq!(
            output,
            b"{\"agentbox\":\"waiting_for_limit\",\"until\":1200}\n"
        );
    }

    #[test]
    fn load_propagates_errors_other_than_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let expected = fs::read(&path).unwrap_err().kind();
        assert_eq!(Checkpoint::load(path).err().unwrap().kind(), expected);
    }

    #[test]
    fn record_session_preserves_checkpoint_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, r#"{"reset":120,"extra":true}"#).unwrap();
        let mut checkpoint = Checkpoint::load(path.clone()).unwrap();
        checkpoint.record_session(Some(Uuid::nil())).unwrap();
        let saved: CheckpointFields = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.session, Some(Uuid::nil().to_string()));
        assert_eq!(saved.reset, Some(SavedReset::Until(120)));
        assert_eq!(saved.remaining["extra"].get(), "true");
    }

    #[test]
    fn set_reset_preserves_other_opaque_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(
            &path,
            r#"{"session":42,"reset":"invalid","extra":{"nested":[true,null]}}"#,
        )
        .unwrap();
        let mut checkpoint = Checkpoint::load(path.clone()).unwrap();
        assert_eq!(checkpoint.session_id(), None);
        checkpoint.set_reset(Some(120)).unwrap();
        let saved: CheckpointFields = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.reset, Some(SavedReset::Until(120)));
        assert_eq!(saved.remaining["session"].get(), "42");
        assert_eq!(saved.remaining["extra"].get(), r#"{"nested":[true,null]}"#);
    }
}
