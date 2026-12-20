//! Interpret provider control events and failed-process diagnostics.

use regex::Regex;
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

/// Provider turn result used to decide whether and when to retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The provider completed a turn.
    Success,
    /// The provider or process failed.
    Failed,
    /// The runner reached the wall-clock limit for this turn.
    TimedOut,
    /// The user must sign in again.
    Login,
    /// Retry after this Unix timestamp.
    Limited(u64),
}

/// One structured line from the supervisor or a provider's stdout.
#[derive(Deserialize)]
pub struct LogEvent {
    /// Supervisor phase. Even a malformed value marks an Agentbox line.
    agentbox: Option<Decoded<String>>,
    /// Supervisor retry deadline in Unix seconds.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pub until: Option<u64>,
    /// Provider event name.
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_optional_field"
    )]
    pub event_type: Option<String>,
    /// Claude event subtype. A system init event carries the session ID.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    subtype: Option<String>,
    /// Codex conversation ID from a thread.started event.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    thread_id: Option<String>,
    /// Claude conversation ID from a system init event.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    session_id: Option<String>,
    /// Model reported for the session or completed turn.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pub model: Option<String>,
    /// Usage for a turn that reports a single aggregate.
    #[serde(default, deserialize_with = "deserialize_optional_object")]
    pub usage: Option<TokenUsage>,
    /// Claude's per-model totals, preferred to the turn-wide aggregate.
    #[serde(
        rename = "modelUsage",
        default,
        deserialize_with = "deserialize_optional_field"
    )]
    model_usage: Option<BTreeMap<String, Decoded<Object<TokenUsage>>>>,
    /// Quota window information from the provider.
    #[serde(default, deserialize_with = "deserialize_optional_object")]
    pub rate_limit_info: Option<RateLimit>,
    /// Codex item used to show the current activity.
    #[serde(default, deserialize_with = "deserialize_optional_object")]
    item: Option<ProviderItem>,
    /// Claude result flag indicating that the turn ended in an error.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    is_error: Option<bool>,
    /// Structured or text provider error used to classify the turn outcome.
    error: Option<ProviderError>,
    /// Top-level provider error code used when there is no error object.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    code: Option<String>,
    /// Error text or assistant content, depending on the event type.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    message: Option<Message>,
    /// Claude result text, also checked for login and quota errors.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    result: Option<String>,
    /// Top-level quota reset used when the error has no nested reset field.
    #[serde(default)]
    resets_at: ResetTime,
}

/// Agentbox's own newline-delimited status output.
#[derive(Default, Serialize)]
pub struct SupervisorEvent {
    /// Phase name used by retained-log readers.
    pub agentbox: &'static str,
    /// Provider name on a turn start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<&'static str>,
    /// Invocation number when the event applies to one turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<u16>,
    /// Retry deadline in Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
}

/// Token counts in the field spellings used by supported providers.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct TokenUsage {
    /// Reported input tokens, using the snake-case spelling.
    #[serde(deserialize_with = "deserialize_optional_field")]
    input_tokens: Option<u64>,
    /// Input tokens in per-model usage that uses camel case.
    #[serde(
        rename = "inputTokens",
        deserialize_with = "deserialize_optional_field"
    )]
    input_tokens_camel: Option<u64>,
    /// Reported output tokens, using the snake-case spelling.
    #[serde(deserialize_with = "deserialize_optional_field")]
    output_tokens: Option<u64>,
    /// Output tokens in per-model usage that uses camel case.
    #[serde(
        rename = "outputTokens",
        deserialize_with = "deserialize_optional_field"
    )]
    output_tokens_camel: Option<u64>,
    /// Cached input tokens reported under Codex's field name.
    #[serde(deserialize_with = "deserialize_optional_field")]
    cached_input_tokens: Option<u64>,
    /// Cached input tokens reported under Claude's snake-case field name.
    #[serde(deserialize_with = "deserialize_optional_field")]
    cache_read_input_tokens: Option<u64>,
    /// Cached input tokens in Claude's camel-case per-model usage.
    #[serde(
        rename = "cacheReadInputTokens",
        deserialize_with = "deserialize_optional_field"
    )]
    cache_read_input_tokens_camel: Option<u64>,
}

/// A rate limit event can report a rejected turn or a quota window update.
#[derive(Deserialize)]
pub struct RateLimit {
    /// Provider outcome for this window. A rejected turn enters quota recovery.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    status: Option<String>,
    /// Name of the provider's quota window.
    #[serde(
        rename = "rateLimitType",
        default,
        deserialize_with = "deserialize_optional_field"
    )]
    pub window: Option<String>,
    /// Provider reset time used by recovery and displayed in the dashboard.
    #[serde(rename = "resetsAt", default)]
    reset: ResetTime,
}

/// Ignore a malformed optional field while keeping the rest of the event.
#[derive(Deserialize)]
#[serde(untagged)]
enum Decoded<T> {
    /// Value matched the type expected by the event parser.
    Valid(T),
    /// Value was consumed so the rest of the event could still be decoded.
    Invalid(IgnoredAny),
}

/// Require named fields even though Serde structs can also read sequences.
#[derive(Deserialize)]
struct Object<T> {
    /// Fields decoded from a JSON object with named keys.
    #[serde(flatten)]
    fields: T,
}

/// Shapes accepted for a provider's error field.
#[derive(Deserialize)]
#[serde(untagged)]
enum ProviderError {
    /// Error reported directly as a string.
    Text(String),
    /// Error object that can include a code and quota reset.
    Details(Object<ErrorDetails>),
    /// Unsupported value kept distinct from an absent error field.
    Other(IgnoredAny),
}

/// Fields used to interpret a structured provider error.
#[derive(Deserialize)]
struct ErrorDetails {
    /// Machine-readable error code.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    code: Option<String>,
    /// Provider's explanation of the error.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    message: Option<String>,
    /// Quota reset time associated with this error.
    #[serde(default)]
    resets_at: ResetTime,
}

/// Message shapes used for error classification and dashboard activity.
#[derive(Deserialize)]
#[serde(untagged)]
enum Message {
    /// Plain text that may contain an error explanation.
    Text(String),
    /// Assistant message with structured content blocks.
    Assistant {
        /// Content in provider order. The dashboard inspects the first block.
        #[serde(default)]
        content: Vec<Decoded<Object<ProviderItem>>>,
    },
}

/// Fields shared by the item and assistant content shapes used in summaries.
#[derive(Deserialize)]
struct ProviderItem {
    /// Provider item kind used as a short activity label.
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_optional_field"
    )]
    item_type: Option<String>,
    /// Tool name when an assistant content block represents a tool call.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    name: Option<String>,
}

/// Preserve the difference between a missing reset and an invalid value.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(untagged)]
enum ResetTime {
    /// No field was sent. A nested error can fall back to the top-level value.
    #[default]
    #[serde(skip_deserializing)]
    Missing,
    /// Reset timestamp given as whole Unix seconds.
    Integer(u64),
    /// Reset timestamp given as Unix seconds with a decimal part.
    Fractional(f64),
    /// Provider explicitly reported an empty reset time.
    Null,
    /// Provider supplied a value with an unsupported JSON shape.
    Invalid(IgnoredAny),
}

impl LogEvent {
    /// Decode a JSON log object and ignore plain text or malformed lines.
    pub fn parse(line: &[u8]) -> Option<Self> {
        // Serde structs also accept sequences. Provider records use named fields.
        if !line.trim_ascii_start().starts_with(b"{") {
            return None;
        }
        serde_json::from_slice(line).ok()
    }

    /// Extract a validated UUID from a session initialization event.
    pub fn resume_session_id(&self) -> Option<Uuid> {
        let id = match self.event_type.as_deref()? {
            "thread.started" => &self.thread_id,
            "system" if self.subtype.as_deref() == Some("init") => &self.session_id,
            _ => return None,
        };
        id.as_deref()?.parse().ok()
    }

    /// Read a turn result from a control event.
    ///
    /// # Panics
    ///
    /// Panics if the built-in reset timestamp expression is invalid.
    pub fn turn_outcome(&self, now: u64) -> Option<Outcome> {
        match self.event_type.as_deref()? {
            "rate_limit_event" => {
                let info = self.rate_limit_info.as_ref()?;
                (info.status.as_deref() == Some("rejected"))
                    .then(|| Outcome::Limited(retry_deadline(info.reset.seconds(), now)))
            }
            "turn.completed" => Some(Outcome::Success),
            "result" if self.is_error != Some(true) => Some(Outcome::Success),
            "error" | "turn.failed" | "result" => {
                let (message, reset) = self.error_details();
                Some(classify_provider_error(&message, reset, now))
            }
            _ => None,
        }
    }

    /// Join the error code, message and result text, and pick the reset
    /// time: the error's own, else the event's top-level one.
    fn error_details(&self) -> (String, ResetTime) {
        let (code, message, reset) = match &self.error {
            Some(ProviderError::Details(error)) => {
                let fields = &error.fields;
                (
                    fields.code.as_deref(),
                    fields.message.as_deref(),
                    fields.resets_at,
                )
            }
            Some(ProviderError::Text(message)) => {
                (None, Some(message.as_str()), ResetTime::Missing)
            }
            Some(ProviderError::Other(_)) => (None, None, ResetTime::Missing),
            None => (
                self.code.as_deref(),
                self.message_text(),
                ResetTime::Missing,
            ),
        };
        let text = format!(
            "{} {} {}",
            code.unwrap_or_default(),
            message.unwrap_or_default(),
            self.result.as_deref().unwrap_or_default()
        );
        let reset = if matches!(reset, ResetTime::Missing) {
            self.resets_at
        } else {
            reset
        };
        (text, reset)
    }

    /// Return the event's message when it is plain text.
    fn message_text(&self) -> Option<&str> {
        match &self.message {
            Some(Message::Text(text)) => Some(text),
            _ => None,
        }
    }

    /// Return the supervisor phase when the line supplies a phase name.
    pub fn supervisor_phase(&self) -> Option<&str> {
        self.agentbox.as_ref()?.value().map(String::as_str)
    }

    /// Identify provider events for log activity timestamps.
    pub fn is_provider_event(&self) -> bool {
        self.agentbox.is_none() && self.event_type.is_some()
    }

    /// Return per-model usage when the provider supplied it.
    pub fn usage_by_model(&self) -> impl Iterator<Item = (&str, Option<&TokenUsage>)> {
        self.model_usage
            .iter()
            .flatten()
            .map(|(name, usage)| (name.as_str(), usage.value().map(|usage| &usage.fields)))
    }

    /// Return the provider item type used to show current activity.
    pub fn item_type(&self) -> Option<&str> {
        self.item.as_ref()?.item_type.as_deref()
    }

    /// Return the first assistant content item's tool name, when available.
    pub fn assistant_tool(&self) -> Option<&str> {
        let Message::Assistant { content } = self.message.as_ref()? else {
            return None;
        };
        content.first()?.value()?.fields.name.as_deref()
    }
}

impl SupervisorEvent {
    /// Serialize one status line to the supervisor's output stream.
    ///
    /// # Errors
    ///
    /// Returns an error if the event cannot be serialized or written.
    pub fn write(&self, mut writer: impl Write) -> io::Result<()> {
        serde_json::to_writer(&mut writer, self)?;
        writeln!(writer)
    }
}

impl TokenUsage {
    /// Return input, output and cached-read counts in provider preference order.
    pub fn counts(&self) -> (u64, u64, u64) {
        (
            self.input_tokens.or(self.input_tokens_camel).unwrap_or(0),
            self.output_tokens.or(self.output_tokens_camel).unwrap_or(0),
            self.cached_input_tokens
                .or(self.cache_read_input_tokens)
                .or(self.cache_read_input_tokens_camel)
                .unwrap_or(0),
        )
    }
}

impl RateLimit {
    /// Return the integral reset timestamp shown by the dashboard.
    pub fn reset_timestamp(&self) -> Option<u64> {
        match self.reset {
            ResetTime::Integer(seconds) => Some(seconds),
            _ => None,
        }
    }
}

impl<T> Decoded<T> {
    /// Return the decoded value, or `None` for a malformed field.
    fn value(&self) -> Option<&T> {
        match self {
            Self::Valid(value) => Some(value),
            Self::Invalid(_) => None,
        }
    }
}

impl ResetTime {
    /// Return the reset as whole Unix seconds, truncating a fractional
    /// value. A missing, null or invalid reset has no time.
    fn seconds(self) -> Option<u64> {
        match self {
            Self::Integer(seconds) => Some(seconds),
            Self::Fractional(seconds) => Some(Duration::try_from_secs_f64(seconds).ok()?.as_secs()),
            _ => None,
        }
    }
}

/// Detect login and quota errors from the tail of provider stderr.
///
/// # Panics
///
/// Panics if the built-in reset timestamp expression is invalid.
pub fn classify_stderr(message: &str, now: u64) -> Outcome {
    classify_provider_error(message, ResetTime::Missing, now)
}

/// Classify a structured or text error, using the reported reset if supplied.
///
/// # Panics
///
/// Panics if the built-in reset timestamp expression is invalid.
fn classify_provider_error(message: &str, reset: ResetTime, now: u64) -> Outcome {
    // Some providers embed the reset timestamp in the error message.
    static RESET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:limit reached\||resets_at[=: ]+)([0-9]{10})\b")
            .expect("the provider reset expression must compile")
    });
    // Match both provider error codes and human-readable messages.
    let text = message.to_ascii_lowercase().replace('_', " ");
    let contains = |phrases: &[&str]| phrases.iter().any(|phrase| text.contains(phrase));
    if contains(&[
        "authentication failed",
        "not logged in",
        "invalid api key",
        "please run /login",
        "token expired",
        "login expired",
        "login reached its time limit",
        "unauthorized",
        "login required",
    ]) {
        return Outcome::Login;
    }
    if contains(&[
        "usage limit",
        "rate limit",
        "quota exceeded",
        "hit your limit",
        "limit reached|",
        "too many requests",
        "out of extra usage",
    ]) {
        let time = match reset {
            ResetTime::Missing | ResetTime::Null => RESET
                .captures(message)
                .and_then(|captures| captures[1].parse().ok()),
            value => value.seconds(),
        };
        return Outcome::Limited(retry_deadline(time, now));
    }
    Outcome::Failed
}

/// Use a future reset in Unix seconds, or fall back to a fixed wait.
fn retry_deadline(reset: Option<u64>, now: u64) -> u64 {
    // Add slack for clock skew and bound the wait when the reset is unknown.
    const MARGIN: u64 = 120;
    const FALLBACK: u64 = 1800;
    match reset {
        Some(time) if time > now && u32::try_from(time).is_ok() => time + MARGIN,
        _ => now + FALLBACK,
    }
}

/// Treat malformed optional fields like absent fields.
///
/// # Errors
///
/// Returns an error when the input cannot be deserialized.
fn deserialize_optional_field<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    match Decoded::deserialize(deserializer)? {
        Decoded::Valid(value) => Ok(Some(value)),
        Decoded::Invalid(_) => Ok(None),
    }
}

/// Decode an optional provider object, discarding values of other shapes.
///
/// # Errors
///
/// Returns an error when the input cannot be deserialized.
fn deserialize_optional_object<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(deserialize_optional_field::<_, Object<T>>(deserializer)?.map(|object| object.fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_requires_a_complete_object() {
        for line in [
            r#"["running",60,"turn.completed"]"#,
            r#"{"type":"result""#,
            "plain text",
        ] {
            assert!(LogEvent::parse(line.as_bytes()).is_none(), "{line}");
        }
        assert!(LogEvent::parse(b"  {\"type\":\"result\"}\n").is_some());
    }

    #[test]
    fn turn_outcome_requests_login_when_claude_session_expires() {
        let event: LogEvent =
            serde_json::from_str(r#"{"type":"result","is_error":true,"result":"Login expired"}"#)
                .unwrap();
        assert_eq!(event.turn_outcome(1000), Some(Outcome::Login));
    }

    #[test]
    fn turn_outcome_uses_provider_errors_with_optional_malformed_fields() {
        for line in [
            r#"{"type":"error","message":"invalid_api_key","usage":"unknown"}"#,
            r#"{"type":"turn.failed","error":"invalid_api_key","model":[]}"#,
            r#"{"type":"turn.failed","error":{"code":"invalid_api_key","message":19}}"#,
        ] {
            let event = LogEvent::parse(line.as_bytes()).unwrap();
            assert_eq!(event.turn_outcome(1000), Some(Outcome::Login), "{line}");
        }
    }

    #[test]
    fn turn_outcome_distinguishes_nested_reset_values() {
        const NOW: u64 = 1000;
        for (line, expected) in [
            (
                r#"{"type":"error","error":{"message":"rate limit"},"resets_at":1200}"#,
                1320,
            ),
            (
                r#"{"type":"error","error":{"message":"rate limit","resets_at":1250},"resets_at":1200}"#,
                1370,
            ),
            (
                r#"{"type":"error","error":{"message":"limit reached|1900000000","resets_at":null},"resets_at":1200}"#,
                1_900_000_120,
            ),
            (
                r#"{"type":"error","error":{"message":"limit reached|1900000000","resets_at":false},"resets_at":1200}"#,
                2800,
            ),
        ] {
            let event = LogEvent::parse(line.as_bytes()).unwrap();
            assert_eq!(
                event.turn_outcome(NOW),
                Some(Outcome::Limited(expected)),
                "{line}"
            );
        }
    }

    #[test]
    fn turn_outcome_ignores_positional_provider_fields() {
        let event = LogEvent::parse(
            br#"{"type":"rate_limit_event","rate_limit_info":["rejected","weekly",1200]}"#,
        )
        .unwrap();
        assert_eq!(event.turn_outcome(1000), None);

        let event =
            LogEvent::parse(br#"{"type":"turn.failed","error":["invalid_api_key",null,null]}"#)
                .unwrap();
        assert_eq!(event.turn_outcome(1000), Some(Outcome::Failed));
    }

    #[test]
    fn is_provider_event_requires_an_event_name_and_no_supervisor_phase() {
        for (line, expected) in [
            (r#"{"type":"new.provider.event"}"#, true),
            (r#"{"type":"new.provider.event","agentbox":null}"#, true),
            (
                r#"{"type":"new.provider.event","agentbox":"running"}"#,
                false,
            ),
            (r#"{"type":"new.provider.event","agentbox":42}"#, false),
            (r#"{"type":42}"#, false),
        ] {
            let event = LogEvent::parse(line.as_bytes()).unwrap();
            assert_eq!(event.is_provider_event(), expected, "{line}");
        }
    }

    #[test]
    fn classify_stderr_requests_login_when_claude_reaches_sign_in_time_limit() {
        assert_eq!(
            classify_stderr("Login reached its time limit", 1000),
            Outcome::Login
        );
    }
}
