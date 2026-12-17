//! Persist a provider session and pending quota reset between invocations.

use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use uuid::Uuid;

/// Session and quota state that survives restarts of one run and provider.
pub struct Checkpoint {
    path: PathBuf,
    fields: Map<String, Value>,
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
            Err(error) if error.kind() == io::ErrorKind::NotFound => Map::new(),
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
        let Some(until) = self
            .fields
            .get("reset")
            .and_then(Value::as_u64)
            .filter(|&n| u32::try_from(n).is_ok())
        else {
            return Ok(());
        };
        if until > now {
            writeln!(
                output,
                "{}",
                json!({"agentbox":"waiting_for_limit","until":until})
            )?;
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
        self.fields.insert("reset".into(), json!(reset));
        self.save()
    }

    /// Save a conversation ID only when the provider reports a new value.
    ///
    /// # Errors
    ///
    /// Returns an error if the checkpoint cannot be saved.
    pub fn record_session(&mut self, session: Option<Uuid>) -> io::Result<()> {
        let Some(id) = session else { return Ok(()) };
        if self.session() == Some(id) {
            return Ok(());
        }
        self.fields.insert("session".into(), json!(id.to_string()));
        self.save()
    }

    /// Return only a validated provider session ID.
    pub fn session(&self) -> Option<Uuid> {
        self.fields.get("session")?.as_str()?.parse().ok()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_for_reset_at_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut state = Checkpoint::load(path.clone()).unwrap();
        state.set_reset(Some(1000)).unwrap();
        let mut output = Vec::new();
        state
            .wait_for_reset(1000, &mut |_| panic!("unexpected sleep"), &mut output)
            .unwrap();
        assert_eq!(output, b"");
        assert_eq!(fs::read_to_string(path).unwrap(), r#"{"reset":null}"#);
    }

    #[test]
    fn record_session_preserves_checkpoint_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, r#"{"reset":120,"extra":true}"#).unwrap();
        let mut state = Checkpoint::load(path.clone()).unwrap();
        state.record_session(Some(Uuid::nil())).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"reset":120,"extra":true,"session":Uuid::nil().to_string()})
        );
    }
}
