//! Interpret provider control events and failed-process diagnostics.

use regex::Regex;
use serde::de::{IgnoredAny, IntoDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::LazyLock;
use std::time::Duration;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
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

/// Provider tags shared by recovery and the dashboard. Unknown names still
/// identify provider activity, unlike a missing or malformed tag.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// Claude session or background task update.
    System,
    /// Claude assistant message.
    Assistant,
    /// Tool results returned to Claude.
    User,
    /// Claude quota update.
    RateLimitEvent,
    /// Claude turn result.
    Result,
    /// Provider diagnostic.
    Error,
    /// Codex session initialization.
    #[serde(rename = "thread.started")]
    ThreadStarted,
    /// Codex item start.
    #[serde(rename = "item.started")]
    ItemStarted,
    /// Codex item completion.
    #[serde(rename = "item.completed")]
    ItemCompleted,
    /// Successful Codex turn.
    #[serde(rename = "turn.completed")]
    TurnCompleted,
    /// Failed Codex turn.
    #[serde(rename = "turn.failed")]
    TurnFailed,
    /// An event the provider added independently of Agentbox.
    #[serde(other)]
    Other,
}

/// One structured line from the supervisor or a provider's stdout.
#[derive(Deserialize)]
pub struct LogEvent {
    /// Supervisor phase. Even a malformed value marks an Agentbox line.
    agentbox: Option<Decoded<String>>,
    /// Supervisor retry deadline in Unix seconds.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pub until: Option<u64>,
    /// Supervisor turn number on a turn start.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pub turn: Option<u16>,
    /// Supervisor turn limit on a turn start.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pub turns: Option<u16>,
    /// Provider event name.
    #[serde(rename = "type", default, deserialize_with = "deserialize_event_kind")]
    pub kind: Option<EventKind>,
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
    /// Quota window information from the provider.
    #[serde(default, deserialize_with = "deserialize_optional_object")]
    pub rate_limit_info: Option<RateLimit>,
    /// Codex item used to show the current activity.
    #[serde(default, deserialize_with = "deserialize_optional_object")]
    item: Option<ProviderItem>,
    /// Claude tool call that started the subagent sending this event. The
    /// lead agent's events have none.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    parent_tool_use_id: Option<String>,
    /// Lead agent's tool call that started a Claude background task, which
    /// a subagent's events name as their parent.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    tool_use_id: Option<String>,
    /// Claude background task, such as a subagent, that a task event reports.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    task_id: Option<String>,
    /// Kind of a started Claude background task, such as `local_agent`.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    task_type: Option<String>,
    /// Summary of a started Claude background task, or what a running one
    /// does now.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    description: Option<String>,
    /// Claude's summary of a finished background task, which explains a
    /// failure.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    summary: Option<String>,
    /// Final state of a Claude background task, such as `completed`.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    status: Option<String>,
    /// RFC 3339 time at which Claude wrote a system or result event.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    written_at: Option<String>,
    /// RFC 3339 time of a Claude assistant or user message.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    timestamp: Option<String>,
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
    /// Turns this supervisor may run before it stops, on a turn start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns: Option<u16>,
    /// Retry deadline in Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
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
    /// Claude's usage for every quota window, keyed by window name.
    #[serde(
        rename = "unifiedWindows",
        default,
        deserialize_with = "deserialize_optional_field"
    )]
    windows: Option<BTreeMap<String, Decoded<Object<QuotaWindow>>>>,
}

/// Usage of one provider quota window.
#[derive(Deserialize)]
struct QuotaWindow {
    /// Fraction of the window used, where 1 is the whole quota.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    utilization: Option<f64>,
    /// Time the window's usage resets.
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
        /// Model that wrote a Claude assistant message.
        #[serde(default, deserialize_with = "deserialize_optional_field")]
        model: Option<String>,
        /// Content in provider order. The dashboard inspects the first block
        /// of an assistant message and every tool result of a user message.
        #[serde(default)]
        content: Vec<Decoded<Object<ProviderItem>>>,
    },
}

/// Fields shared by the item, tool call and tool result shapes used in
/// summaries.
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
    /// Tool call ID, which the call's result names in `tool_use_id`.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    id: Option<String>,
    /// Tool call arguments the dashboard shows.
    #[serde(default, deserialize_with = "deserialize_optional_object")]
    input: Option<ToolInput>,
    /// Tool call that a tool result answers.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    tool_use_id: Option<String>,
    /// Whether a tool result reports a failed call.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    is_error: Option<bool>,
    /// Output of a tool result.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    content: Option<ToolOutput>,
}

/// Tool call arguments the dashboard shows for a call.
#[derive(Deserialize)]
struct ToolInput {
    /// Shell command of a Bash call.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    command: Option<String>,
    /// File a Read, Edit or Write call works on.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    file_path: Option<String>,
    /// Search pattern of a Grep or Glob call.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pattern: Option<String>,
    /// The agent's summary of a call with none of the fields above, such as
    /// an Agent call.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    description: Option<String>,
}

/// Output shapes of a tool result.
#[derive(Deserialize)]
#[serde(untagged)]
enum ToolOutput {
    /// Output given as one string.
    Text(String),
    /// Output given as content blocks. Text blocks carry the message.
    Blocks(Vec<Decoded<Object<TextBlock>>>),
}

/// A content block of a tool result.
#[derive(Deserialize)]
struct TextBlock {
    /// Text of a text block. Other blocks have none.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    text: Option<String>,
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
        if !self.is_session_start() {
            return None;
        }
        let id = match self.kind? {
            EventKind::ThreadStarted => &self.thread_id,
            _ => &self.session_id,
        };
        id.as_deref()?.parse().ok()
    }

    /// Identify the event that opens a provider session: Codex's
    /// `thread.started` or Claude's `system` event with the `init` subtype.
    /// Claude's other `system` events report progress within a session.
    pub fn is_session_start(&self) -> bool {
        match self.kind {
            Some(EventKind::ThreadStarted) => true,
            Some(EventKind::System) => self.subtype.as_deref() == Some("init"),
            _ => false,
        }
    }

    /// Read a turn result from a control event.
    ///
    /// # Panics
    ///
    /// Panics if the built-in reset timestamp expression is invalid.
    pub fn turn_outcome(&self, now: u64) -> Option<Outcome> {
        if let Some((message, reset)) = self.failure_details() {
            return Some(classify_provider_error(&message, reset, now));
        }
        match self.kind? {
            EventKind::RateLimitEvent => {
                let info = self.rate_limit_info.as_ref()?;
                (info.status.as_deref() == Some("rejected"))
                    .then(|| Outcome::Limited(retry_deadline(info.reset.seconds(), now)))
            }
            EventKind::TurnCompleted | EventKind::Result => Some(Outcome::Success),
            _ => None,
        }
    }

    /// Return the trimmed diagnostic for a failed turn with a message.
    pub fn turn_error(&self) -> Option<String> {
        let (text, _) = self.failure_details()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    /// Join the failed turn's diagnostic fields. A nested reset takes
    /// precedence over the event's deadline, even when explicitly null.
    fn failure_details(&self) -> Option<(String, ResetTime)> {
        match self.kind? {
            EventKind::Error | EventKind::TurnFailed => {}
            EventKind::Result if self.is_error == Some(true) => {}
            _ => return None,
        }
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
        Some((text, reset))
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
        self.agentbox.is_none() && self.kind.is_some()
    }

    /// Return the provider item type used to show current activity.
    pub fn item_type(&self) -> Option<&str> {
        self.item.as_ref()?.item_type.as_deref()
    }

    /// Return the model that wrote an assistant message. Claude names the
    /// messages it makes up itself, such as an error notice, `<synthetic>`,
    /// so those have none.
    pub fn assistant_model(&self) -> Option<&str> {
        let Message::Assistant { model, .. } = self.message.as_ref()? else {
            return None;
        };
        model.as_deref().filter(|model| *model != "<synthetic>")
    }

    /// Return the first assistant content item's tool name, when available.
    pub fn assistant_tool(&self) -> Option<&str> {
        self.first_assistant_item()?.name.as_deref()
    }

    /// Return the first assistant tool call's ID.
    pub fn assistant_tool_id(&self) -> Option<&str> {
        self.first_assistant_item()?.id.as_deref()
    }

    /// Return what the first assistant tool call runs or works on: its
    /// command, else its file, else its search pattern, else the agent's
    /// description. Blank fields are skipped.
    pub fn assistant_tool_command(&self) -> Option<&str> {
        let input = self.first_assistant_item()?.input.as_ref()?;
        [
            &input.command,
            &input.file_path,
            &input.pattern,
            &input.description,
        ]
        .into_iter()
        .find_map(|field| field.as_deref().filter(|text| !text.trim().is_empty()))
    }

    /// Return each failed tool result of a message: the ID of the call it
    /// answers and its output text, with text blocks joined by newlines.
    pub fn tool_errors(&self) -> Vec<(&str, String)> {
        let Some(Message::Assistant { content, .. }) = &self.message else {
            return Vec::new();
        };
        content
            .iter()
            .filter_map(|block| {
                let block = &block.value()?.fields;
                if block.item_type.as_deref() != Some("tool_result") || block.is_error != Some(true)
                {
                    return None;
                }
                let id = block.tool_use_id.as_deref()?;
                let output = block.content.as_ref().map_or_default(ToolOutput::text);
                Some((id, output))
            })
            .collect()
    }

    /// Return the time Claude wrote the event, or sent its message, in Unix
    /// seconds.
    pub fn written_at(&self) -> Option<u64> {
        let text = self.written_at.as_deref().or(self.timestamp.as_deref())?;
        let time = OffsetDateTime::parse(text, &Rfc3339).ok()?;
        u64::try_from(time.unix_timestamp()).ok()
    }

    /// Return a started Claude background task's ID, kind and summary.
    pub fn task_started(&self) -> Option<(&str, &str, Option<&str>)> {
        if self.subtype.as_deref() != Some("task_started") {
            return None;
        }
        Some((
            self.task_id.as_deref()?,
            self.task_type.as_deref()?,
            self.description.as_deref(),
        ))
    }

    /// Return the tool call that started a Claude background task.
    pub fn task_tool_use_id(&self) -> Option<&str> {
        self.tool_use_id.as_deref()
    }

    /// Return a running Claude background task's ID and what it does now.
    pub fn task_progress(&self) -> Option<(&str, Option<&str>)> {
        if self.subtype.as_deref() != Some("task_progress") {
            return None;
        }
        Some((self.task_id.as_deref()?, self.description.as_deref()))
    }

    /// Return a finished Claude background task's ID, final state and
    /// summary.
    pub fn task_finished(&self) -> Option<(&str, Option<&str>, Option<&str>)> {
        if self.subtype.as_deref() != Some("task_notification") {
            return None;
        }
        Some((
            self.task_id.as_deref()?,
            self.status.as_deref(),
            self.summary.as_deref(),
        ))
    }

    /// Return the Claude tool call that started the subagent sending this
    /// event. The lead agent's events have none.
    pub fn parent_tool_use_id(&self) -> Option<&str> {
        self.parent_tool_use_id.as_deref()
    }

    /// Return the first decoded content block of an assistant message.
    fn first_assistant_item(&self) -> Option<&ProviderItem> {
        let Message::Assistant { content, .. } = self.message.as_ref()? else {
            return None;
        };
        Some(&content.first()?.value()?.fields)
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

impl RateLimit {
    /// Return each quota window's name, used fraction and reset time in Unix
    /// seconds. Claude's per-window usage takes precedence. Without it, the
    /// event's own window is returned with its reset time and no usage.
    pub fn windows(&self) -> Vec<(&str, Option<f64>, Option<u64>)> {
        if let Some(windows) = &self.windows {
            return windows
                .iter()
                .filter_map(|(name, window)| {
                    let window = &window.value()?.fields;
                    Some((name.as_str(), window.utilization, window.reset.seconds()))
                })
                .collect();
        }
        let window = self.window.as_deref().unwrap_or("quota");
        vec![(window, None, self.reset.seconds())]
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

impl ToolOutput {
    /// Preserve the order of text blocks and skip non-text content.
    fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| block.value()?.fields.text.as_deref())
                .collect::<Vec<_>>()
                .join("\n"),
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

/// Decode only string tags. A derived enum also accepts objects such as
/// `{"error":null}`, which are malformed in a provider's type field.
///
/// # Errors
///
/// Propagates deserializer failures.
fn deserialize_event_kind<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<EventKind>, D::Error> {
    deserialize_optional_field::<_, String>(deserializer)?
        .map(|name| EventKind::deserialize(name.into_deserializer()))
        .transpose()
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
mod tests;
