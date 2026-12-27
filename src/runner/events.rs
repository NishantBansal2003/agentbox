//! Interpret provider control events and failed-process diagnostics.

use crate::agent::Agent;
use regex::Regex;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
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

/// A complete JSON object that neither producer recognizes is still
/// structured output, not a sandbox diagnostic.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum LogEvent {
    Supervisor(SupervisorEvent),
    Provider(ProviderLine),
    Other(IgnoredAny),
}

/// The supervisor writes one complete record per transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
#[serde(tag = "agentbox", rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum SupervisorEvent {
    Running { agent: Agent, turn: u16, turns: u16 },
    TurnFailed { turn: u16 },
    TurnTimeout { turn: u16 },
    Retry { until: u64 },
    WaitingForLimit { until: u64 },
    Stalled { until: u64 },
    Continuing { until: u64 },
    LoginRequired,
    Done,
}

/// Common metadata. Claude can send both timestamps on one line.
#[derive(Deserialize)]
pub struct ProviderLine {
    #[serde(default)]
    written_at: Decoded<String>,
    #[serde(default)]
    timestamp: Decoded<String>,
    /// Fields owned by this event type.
    #[serde(flatten)]
    pub event: ProviderEvent,
}

/// Unknown events still count as activity.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderEvent {
    System(Decoded<System>),
    Assistant(Assistant),
    User(User),
    RateLimitEvent(Limit),
    Result(TurnResult),
    Error(TurnResult),
    #[serde(rename = "thread.started")]
    ThreadStarted(SessionStart),
    #[serde(rename = "item.started")]
    ItemStarted(ItemEvent),
    #[serde(rename = "item.completed")]
    ItemCompleted(ItemEvent),
    #[serde(rename = "turn.completed")]
    TurnCompleted,
    #[serde(rename = "turn.failed")]
    TurnFailed(TurnResult),
    #[serde(other)]
    Other,
}

/// Claude session and background task notifications.
#[derive(Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum System {
    Init(SessionStart),
    TaskStarted(TaskStart),
    TaskProgress(TaskProgress),
    TaskNotification(TaskEnd),
    #[serde(other)]
    Other,
}

/// The two task kinds shown on the dashboard.
#[derive(Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    LocalAgent,
    LocalBash,
}

/// A rejected window ends the turn. Other updates only report usage.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LimitStatus {
    Rejected,
}

/// Malformed optional values must not discard the surrounding event.
#[derive(Default, Deserialize)]
#[serde(untagged)]
pub enum Decoded<T> {
    Valid(T),
    Invalid(IgnoredAny),
    #[default]
    #[serde(skip)]
    Missing,
}

/// Session identifiers from Claude and Codex.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct SessionStart {
    /// Claude conversation ID.
    session_id: Decoded<String>,
    /// Codex conversation ID.
    thread_id: Decoded<String>,
    /// Model selected at session start.
    pub model: Decoded<String>,
}

/// Claude started a background task.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct TaskStart {
    /// Task identifier retained across resumes.
    pub task_id: Decoded<String>,
    /// Agent or background command.
    pub task_type: Decoded<TaskKind>,
    /// Call that started the task.
    pub tool_use_id: Decoded<String>,
    /// Initial description.
    pub description: Decoded<String>,
}

/// A new description of a running task.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct TaskProgress {
    /// Task identifier.
    pub task_id: Decoded<String>,
    /// Current activity.
    pub description: Decoded<String>,
}

/// A background task finished.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct TaskEnd {
    /// Task identifier.
    pub task_id: Decoded<String>,
    /// Final state.
    pub status: Decoded<String>,
    /// Explanation of the result.
    pub summary: Decoded<String>,
}

/// A result or failure from either provider.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct TurnResult {
    /// Claude result failure flag.
    is_error: Decoded<bool>,
    /// Nested diagnostic.
    error: Decoded<ProviderError>,
    /// Top-level error code.
    code: Decoded<String>,
    /// Top-level diagnostic.
    message: Decoded<String>,
    /// Claude result text.
    result: Decoded<String>,
    /// Top-level reset time.
    resets_at: Decoded<f64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ProviderError {
    Text(String),
    Details(ErrorDetails),
}

/// A structured diagnostic.
#[derive(Default, Deserialize)]
#[serde(default)]
struct ErrorDetails {
    /// Error code.
    code: Decoded<String>,
    /// Error message.
    message: Decoded<String>,
    /// Quota reset time.
    resets_at: Decoded<f64>,
}

/// Claude rate limit notification.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Limit {
    /// Window details.
    pub rate_limit_info: Decoded<RateLimit>,
}

/// Quota information for a provider turn.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct RateLimit {
    /// Rejection triggers recovery.
    status: Decoded<LimitStatus>,
    /// Window name.
    #[serde(rename = "rateLimitType")]
    pub window: Decoded<String>,
    /// Reset time in seconds.
    #[serde(rename = "resetsAt")]
    pub reset: Decoded<f64>,
    /// Per-window usage, when available.
    #[serde(rename = "unifiedWindows")]
    pub windows: Decoded<BTreeMap<String, Decoded<QuotaWindow>>>,
}

/// One provider quota window.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct QuotaWindow {
    /// Fraction used.
    pub utilization: Decoded<f64>,
    /// Time the window resets.
    #[serde(rename = "resetsAt")]
    pub reset: Decoded<f64>,
}

/// Codex started or finished an item.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ItemEvent {
    /// Activity details.
    pub item: Decoded<Item>,
}

/// Codex activity label.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Item {
    /// Provider-defined item type.
    #[serde(rename = "type")]
    pub kind: Decoded<String>,
}

/// Claude assistant message.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Assistant {
    /// Call that launched the subagent, absent for the lead.
    pub parent_tool_use_id: Decoded<String>,
    /// Model and content blocks.
    message: Decoded<AssistantMessage>,
}

/// Content supplied by the model.
#[derive(Default, Deserialize)]
#[serde(default)]
struct AssistantMessage {
    /// Model name.
    model: Decoded<String>,
    /// Blocks in provider order.
    content: Decoded<Vec<Decoded<ToolCall>>>,
}

/// Assistant content blocks can name a tool independently of their type.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ToolCall {
    /// Provider-defined tool name.
    pub name: Decoded<String>,
    /// Call identifier.
    pub id: Decoded<String>,
    /// Tool arguments.
    input: Decoded<ToolInput>,
}

/// Arguments useful for describing a tool call.
#[derive(Default, Deserialize)]
#[serde(default)]
struct ToolInput {
    /// Shell command.
    command: Decoded<String>,
    /// File being accessed.
    file_path: Decoded<String>,
    /// Search pattern.
    pattern: Decoded<String>,
    /// Description for other calls.
    description: Decoded<String>,
}

/// Claude user message containing tool results.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct User {
    /// Response to the assistant.
    message: Decoded<UserMessage>,
}

/// Tool results in provider order.
#[derive(Default, Deserialize)]
#[serde(default)]
struct UserMessage {
    /// Message blocks.
    content: Decoded<Vec<Decoded<UserBlock>>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum UserBlock {
    ToolResult(ToolResult),
}

/// The result of a tool call.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ToolResult {
    /// ID of the original call.
    pub tool_use_id: Decoded<String>,
    /// Whether the call failed.
    is_error: Decoded<bool>,
    /// Text or output blocks.
    content: Decoded<ToolOutput>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ToolOutput {
    Text(String),
    Blocks(Vec<Decoded<TextBlock>>),
}

/// Text in a tool result.
#[derive(Default, Deserialize)]
#[serde(default)]
struct TextBlock {
    /// Absent for non-text blocks.
    text: Decoded<String>,
}

impl LogEvent {
    /// Decode complete JSON objects, leaving plain text for sandbox messages.
    pub fn parse(line: &[u8]) -> Option<Self> {
        if !line.trim_ascii_start().starts_with(b"{") {
            return None;
        }
        serde_json::from_slice(line).ok()
    }
}

impl ProviderLine {
    /// Return the validated conversation ID at session start.
    pub fn resume_session_id(&self) -> Option<Uuid> {
        let id = match &self.event {
            ProviderEvent::ThreadStarted(session) => &session.thread_id,
            ProviderEvent::System(Decoded::Valid(System::Init(session))) => &session.session_id,
            _ => return None,
        };
        id.text()?.parse().ok()
    }

    /// Read a turn result or quota rejection. The built-in reset pattern
    /// must be a valid regular expression.
    pub fn turn_outcome(&self, now: u64) -> Option<Outcome> {
        if let Some(turn) = self.failure() {
            return Some(classify_provider_error(
                &turn.diagnostic(),
                turn.reset(),
                now,
            ));
        }
        match &self.event {
            ProviderEvent::RateLimitEvent(event) => {
                let limit = event.rate_limit_info.value()?;
                let LimitStatus::Rejected = limit.status.value()?;
                Some(Outcome::Limited(retry_deadline(limit.reset.seconds(), now)))
            }
            ProviderEvent::TurnCompleted | ProviderEvent::Result(_) => Some(Outcome::Success),
            _ => None,
        }
    }

    /// Diagnostic for a failed turn, if the provider supplied one.
    pub fn turn_error(&self) -> Option<String> {
        let text = self.failure()?.diagnostic();
        (!text.is_empty()).then_some(text)
    }

    fn failure(&self) -> Option<&TurnResult> {
        match &self.event {
            ProviderEvent::Result(turn) if turn.is_error.value() == Some(&true) => Some(turn),
            ProviderEvent::Error(turn) | ProviderEvent::TurnFailed(turn) => Some(turn),
            _ => None,
        }
    }

    /// Time Claude wrote the event, in Unix seconds.
    pub fn written_at(&self) -> Option<u64> {
        let text = self.written_at.text().or(self.timestamp.text())?;
        u64::try_from(text.parse::<jiff::Timestamp>().ok()?.as_second()).ok()
    }
}

impl SupervisorEvent {
    /// Return the next scheduled turn time for a wait.
    pub fn until(self) -> Option<u64> {
        match self {
            Self::Retry { until }
            | Self::WaitingForLimit { until }
            | Self::Continuing { until }
            | Self::Stalled { until } => Some(until),
            _ => None,
        }
    }

    /// Write one JSON line, propagating encoding and output errors.
    pub fn write(&self, mut writer: impl Write) -> io::Result<()> {
        serde_json::to_writer(&mut writer, self)?;
        writeln!(writer)
    }
}

impl<T> Decoded<T> {
    /// Borrow a well-formed optional field.
    pub fn value(&self) -> Option<&T> {
        if let Self::Valid(value) = self {
            Some(value)
        } else {
            None
        }
    }
}

impl Decoded<String> {
    /// Borrow a string field without allocating.
    pub fn text(&self) -> Option<&str> {
        self.value().map(String::as_str)
    }
}

impl Decoded<f64> {
    /// Truncate fractional Unix timestamps.
    pub fn seconds(&self) -> Option<u64> {
        Some(Duration::try_from_secs_f64(*self.value()?).ok()?.as_secs())
    }
}

impl TurnResult {
    fn diagnostic(&self) -> String {
        let (code, message) = match self.error.value() {
            Some(ProviderError::Details(fields)) => (fields.code.text(), fields.message.text()),
            Some(ProviderError::Text(message)) => (None, Some(message.as_str())),
            None => (self.code.text(), self.message.text()),
        };
        format!(
            "{} {} {}",
            code.unwrap_or_default(),
            message.unwrap_or_default(),
            self.result.text().unwrap_or_default()
        )
        .trim()
        .to_owned()
    }

    fn reset(&self) -> Option<u64> {
        let nested = match self.error.value() {
            Some(ProviderError::Details(fields)) => fields.resets_at.seconds(),
            _ => None,
        };
        nested.or_else(|| self.resets_at.seconds())
    }
}

impl Assistant {
    /// Synthetic notices do not identify a model.
    pub fn model(&self) -> Option<&str> {
        self.message
            .value()?
            .model
            .text()
            .filter(|model| *model != "<synthetic>")
    }

    /// Only the first block determines the visible activity.
    pub fn first(&self) -> Option<&ToolCall> {
        self.message.value()?.content.value()?.first()?.value()
    }
}

impl ToolCall {
    /// Prefer the command, then the file, pattern or description.
    pub fn command(&self) -> Option<&str> {
        let input = self.input.value()?;
        [
            &input.command,
            &input.file_path,
            &input.pattern,
            &input.description,
        ]
        .into_iter()
        .find_map(|field| field.text().filter(|text| !text.trim().is_empty()))
    }
}

impl User {
    /// Failed tool results in provider order.
    pub fn failures(&self) -> impl Iterator<Item = &ToolResult> {
        self.message
            .value()
            .and_then(|m| m.content.value())
            .into_iter()
            .flatten()
            .filter_map(|block| {
                let UserBlock::ToolResult(result) = block.value()?;
                (result.is_error.value() == Some(&true)).then_some(result)
            })
    }
}

impl ToolResult {
    /// Join text blocks in provider order.
    pub fn output(&self) -> String {
        match self.content.value() {
            Some(ToolOutput::Text(text)) => text.clone(),
            Some(ToolOutput::Blocks(blocks)) => blocks
                .iter()
                .filter_map(|block| block.value()?.text.text())
                .collect::<Vec<_>>()
                .join("\n"),
            None => String::new(),
        }
    }
}

/// Detect login and quota errors from the tail of provider stderr.
///
/// # Panics
///
/// Panics if the built-in reset timestamp expression is invalid.
pub fn classify_stderr(message: &str, now: u64) -> Outcome {
    classify_provider_error(message, None, now)
}

/// Classify a structured or text error, using the reported reset if supplied.
///
/// # Panics
///
/// Panics if the built-in reset timestamp expression is invalid.
fn classify_provider_error(message: &str, reset: Option<u64>, now: u64) -> Outcome {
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
        let time = reset.or_else(|| RESET.captures(message)?.get(1)?.as_str().parse().ok());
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

#[cfg(test)]
mod tests;
