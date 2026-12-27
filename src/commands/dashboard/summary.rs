//! Fold appended supervisor and provider records into the visible run history.

use crate::runner::events::{
    Assistant, Decoded, LogEvent, ProviderEvent, ProviderLine, RateLimit, SupervisorEvent, System,
    TaskKind,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::time::UNIX_EPOCH;

/// Number of rows shown under recent tool calls for each task. Consecutive
/// identical calls share a row.
const RECENT_TOOLS: usize = 10;
/// Number of recent tool calls kept for each task, so that a failure can
/// still name a call that is no longer shown.
const TOOL_HISTORY: usize = 100;
/// Longest command kept for a tool call, in characters. Longer ones are cut.
const COMMAND_CHARS: usize = 2000;
/// Characters kept from the end of a failure's output, where shell errors
/// usually are. Its first line is kept too.
const ERROR_CHARS: usize = 500;
/// Longest first line shown before a command or error is expanded.
pub const LINE_CHARS: usize = 120;
/// Longest subagent name shown beside the subagent's tool calls.
const AGENT_CHARS: usize = 40;
/// Number of finished subagents and background commands kept and shown.
const FINISHED_TASKS: usize = 5;
/// Bytes kept from the end of the log's read part. When they change, the
/// log was started again, even if it has since grown past the old size.
const LOG_CHECK_BYTES: usize = 64;

/// Model usage and latest activity reconstructed from a task's retained log.
#[derive(Default)]
pub struct RunSummary {
    /// Model of the lead agent's latest message, else of its session.
    pub lead_model: Option<String>,
    /// Latest supervisor update, provider activity or tool.
    pub activity: Activity,
    /// Latest usage reported for each provider quota window, by name.
    pub quotas: BTreeMap<String, Quota>,
    /// The last tool calls, oldest first, at most [`TOOL_HISTORY`].
    pub recent_tools: VecDeque<ToolCall>,
    /// Current turn and its configured limit.
    pub turn: Option<Turn>,
    /// Error of the latest turn when it failed, kept by [`keep_error`].
    pub turn_error: Option<String>,
    /// Latest plain-text line since the turn started, such as a sandbox
    /// failure, kept by [`keep_error`].
    pub sandbox_message: Option<String>,
    /// Time of the log's first timed event, in Unix seconds. A run's log
    /// starts with the run and grows across resumes.
    pub run_started: Option<u64>,
    /// Time the current provider session started, in Unix seconds.
    pub turn_started: Option<u64>,
    /// Time the log last changed, in Unix seconds.
    pub last_output: Option<u64>,
    /// Running subagents and background commands, and the last
    /// [`FINISHED_TASKS`] finished ones, in start order.
    pub tasks: Vec<BackgroundTask>,
    /// Name and model by the ID of the lead's first call.
    pub subagents: HashMap<String, Subagent>,
    /// ID of the lead's call that first started each subagent, by task ID.
    /// A subagent resumed by a later call keeps its task ID, and its events
    /// still name the first call.
    pub subagent_calls: HashMap<String, String>,
}

/// Current dashboard activity. A tool name cannot be a supervisor state.
#[derive(Default, Debug, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Starting,
    Supervisor(SupervisorEvent),
    SessionStarted,
    TurnEnded,
    Responding,
    Tool(String),
}

/// Turn numbers supplied together on every start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
    /// Current attempt.
    pub number: u16,
    /// Maximum number of consecutive attempts.
    pub limit: u16,
}

/// A resumed subagent keeps the identity of its first call.
#[derive(Debug, Default)]
pub struct Subagent {
    /// Short description provided by the lead.
    pub name: Option<String>,
    /// Latest model reported by this subagent.
    pub model: Option<String>,
}

/// Latest report for one provider quota window.
#[derive(Default)]
pub struct Quota {
    /// Fraction of the window used, where 1 is the whole quota.
    pub used: Option<f64>,
    /// Reset time in Unix seconds.
    pub reset: Option<u64>,
}

/// One tool call shown under recent tool calls or recent errors.
pub struct ToolCall {
    /// Who made the call: `lead`, or the subagent's name.
    pub agent: String,
    /// Tool name, such as `Bash` or `Agent`.
    pub tool: String,
    /// Provider ID that the call's result refers to.
    pub id: Option<String>,
    /// What the call runs or works on, cut to [`COMMAND_CHARS`].
    pub command: Option<String>,
    /// Time of the call, or of the failure in recent errors, in Unix seconds.
    pub at: Option<u64>,
    /// Output of a failed call, kept by [`keep_error`].
    pub error: Option<String>,
}

/// A subagent or background command that Claude reported starting.
pub struct BackgroundTask {
    /// Claude's ID for the task, which its later events repeat.
    pub id: String,
    /// Whether the task is a subagent rather than a background command.
    pub subagent: bool,
    /// ID of the lead's call that first started a subagent, which the
    /// subagent's events name as their parent.
    pub call: Option<String>,
    /// The subagent's description or the command, cut to [`COMMAND_CHARS`].
    pub description: Option<String>,
    /// What a running subagent does now, cut to [`LINE_CHARS`].
    pub progress: Option<String>,
    /// Start time in Unix seconds.
    pub started: Option<u64>,
    /// Final information once Claude reports completion.
    pub finished: Option<Finished>,
}

/// Final state of a completed background task.
pub struct Finished {
    /// End time in Unix seconds.
    pub ended: Option<u64>,
    /// Final state Claude reported, such as `completed`.
    pub status: Option<String>,
    /// Claude's explanation of a failed task, kept by [`keep_error`].
    pub failure: Option<String>,
}

/// A run summary and the log offset it has read up to.
#[derive(Default)]
pub struct LogSummary {
    /// Byte offset just past the last complete line already summarized.
    offset: u64,
    /// The last [`LOG_CHECK_BYTES`] bytes before `offset`, or fewer.
    tail: Vec<u8>,
    /// Totals and activity from the lines before `offset`.
    pub summary: RunSummary,
}

impl LogSummary {
    /// Summarize the complete lines added since the last update. A log that
    /// is shorter, or whose bytes before the offset changed, was started
    /// again, so the summary starts again.
    ///
    /// # Errors
    ///
    /// Reports a log that cannot be read.
    pub fn update(&mut self, mut log: File) -> io::Result<()> {
        let metadata = log.metadata()?;
        if metadata.len() < self.offset || !self.tail_matches(&mut log)? {
            *self = Self::default();
        }
        self.summary.last_output = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_secs());
        log.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        log.read_to_end(&mut bytes)?;
        // Leave a partial last line for the next update.
        let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(());
        };
        for line in bytes[..end].split(|byte| *byte == b'\n') {
            match LogEvent::parse(line) {
                Some(event) => self.summary.record_event(&event),
                None => self.summary.record_text(line),
            }
        }
        let read = &bytes[..=end];
        self.tail
            .extend_from_slice(&read[read.len().saturating_sub(LOG_CHECK_BYTES)..]);
        self.tail
            .drain(..self.tail.len().saturating_sub(LOG_CHECK_BYTES));
        self.offset += u64::try_from(read.len()).expect("a read buffer length fits in u64");
        Ok(())
    }

    /// Check whether the log still holds the kept tail just before the
    /// offset.
    ///
    /// # Errors
    ///
    /// Reports a log that cannot be read.
    fn tail_matches(&self, log: &mut File) -> io::Result<bool> {
        let length = u64::try_from(self.tail.len()).expect("the tail length fits in u64");
        log.seek(SeekFrom::Start(self.offset - length))?;
        let mut bytes = vec![0; self.tail.len()];
        log.read_exact(&mut bytes)?;
        Ok(bytes == self.tail)
    }
}

impl Activity {
    /// Only a supervisor wait schedules another turn.
    pub fn retry_at(&self) -> Option<u64> {
        match self {
            Self::Supervisor(event) => event.until(),
            _ => None,
        }
    }
}

impl RunSummary {
    /// Fold a supervisor update or provider event into the run summary.
    pub fn record_event(&mut self, line: &LogEvent) {
        match line {
            LogEvent::Supervisor(event) => {
                self.activity = Activity::Supervisor(*event);
                if let SupervisorEvent::Running { turn, turns, .. } = *event {
                    self.turn = Some(Turn {
                        number: turn,
                        limit: turns,
                    });
                    self.turn_error = None;
                    self.sandbox_message = None;
                }
            }
            LogEvent::Provider(provider) => self.record_provider(provider),
            LogEvent::Other(_) => {}
        }
    }

    fn record_provider(&mut self, provider: &ProviderLine) {
        let at = provider.written_at();
        self.run_started = self.run_started.or(at);
        match &provider.event {
            ProviderEvent::RateLimitEvent(update) => {
                if let Some(limit) = update.rate_limit_info.value() {
                    self.record_quotas(limit);
                }
            }
            ProviderEvent::Result(_) | ProviderEvent::TurnCompleted => {
                self.turn_error = provider.turn_error().as_deref().map(keep_error);
                self.activity = Activity::TurnEnded;
            }
            ProviderEvent::Error(_) | ProviderEvent::TurnFailed(_) => {
                self.turn_error = provider.turn_error().as_deref().map(keep_error);
            }
            ProviderEvent::System(Decoded::Valid(System::Init(session)))
            | ProviderEvent::ThreadStarted(session) => {
                if let Some(model) = session.model.value() {
                    self.lead_model = Some(model.clone());
                }
                self.activity = Activity::SessionStarted;
                self.turn_started = at;
            }
            ProviderEvent::System(Decoded::Valid(task)) => self.record_task(task, at),
            ProviderEvent::ItemStarted(item) | ProviderEvent::ItemCompleted(item) => {
                let tool = item
                    .item
                    .value()
                    .and_then(|item| item.kind.text())
                    .unwrap_or("working");
                self.activity = Activity::Tool(tool.into());
                // A completed item was already listed when it started.
                if matches!(provider.event, ProviderEvent::ItemStarted(_)) {
                    self.record_tool_call(ToolCall {
                        agent: "lead".into(),
                        tool: tool.into(),
                        id: None,
                        command: None,
                        at: None,
                        error: None,
                    });
                }
            }
            ProviderEvent::Assistant(message) => self.record_assistant(message, at),
            ProviderEvent::User(message) => {
                for result in message.failures() {
                    if let Some(id) = result.tool_use_id.text() {
                        self.record_tool_error(id, &result.output());
                    }
                }
            }
            _ => {}
        }
    }

    /// Track the assistant's model even when its message has no tool call.
    fn record_assistant(&mut self, event: &Assistant, at: Option<u64>) {
        let parent = event.parent_tool_use_id.text();
        if let Some(model) = event.model() {
            if let Some(parent) = parent {
                self.subagents.entry(parent.into()).or_default().model = Some(model.into());
            } else {
                self.lead_model = Some(model.into());
            }
        }
        self.activity = Activity::Responding;
        let Some(call) = event.first() else { return };
        let Some(tool) = call.name.text() else { return };
        self.activity = Activity::Tool(tool.into());
        let id = call.id.text();
        let command = call.command();
        if parent.is_none()
            && matches!(tool, "Agent" | "Task")
            && let (Some(id), Some(name)) = (id, command)
        {
            self.subagents.entry(id.into()).or_default().name = Some(cut(name, AGENT_CHARS));
        }
        self.record_tool_call(ToolCall {
            agent: self.agent_name(parent),
            tool: tool.into(),
            id: id.map(str::to_owned),
            command: command.map(|text| cut(text, COMMAND_CHARS)),
            at,
            error: None,
        });
    }

    /// Remember a non-empty plain-text log line, without control characters,
    /// as the sandbox's latest message.
    fn record_text(&mut self, line: &[u8]) {
        let text: String = String::from_utf8_lossy(line)
            .chars()
            .filter(|ch| !ch.is_control())
            .collect();
        let text = text.trim();
        if !text.is_empty() {
            self.sandbox_message = Some(keep_error(text));
        }
    }

    /// Remember the latest usage and reset time of each quota window. A
    /// report without usage keeps the usage reported before it.
    fn record_quotas(&mut self, limit: &RateLimit) {
        if let Some(windows) = limit.windows.value() {
            for (name, window) in windows {
                let Some(window) = window.value() else {
                    continue;
                };
                let quota = self.quotas.entry(name.clone()).or_default();
                quota.used = window.utilization.value().copied().or(quota.used);
                quota.reset = window.reset.seconds().or(quota.reset);
            }
        } else {
            let name = limit.window.text().unwrap_or("quota");
            let quota = self.quotas.entry(name.into()).or_default();
            quota.reset = limit.reset.seconds().or(quota.reset);
        }
    }

    /// Resumed tasks reuse the ID and keep the first call as their parent.
    fn record_task(&mut self, event: &System, at: Option<u64>) {
        match event {
            System::TaskStarted(start) => {
                let (Some(id), Some(kind)) = (start.task_id.value(), start.task_type.value())
                else {
                    return;
                };
                let call = start.tool_use_id.value().map(|call| {
                    self.subagent_calls
                        .entry(id.clone())
                        .or_insert_with(|| call.clone())
                        .clone()
                });
                self.tasks.push(BackgroundTask {
                    id: id.clone(),
                    subagent: *kind == TaskKind::LocalAgent,
                    call,
                    description: start
                        .description
                        .text()
                        .map(|text| cut(text, COMMAND_CHARS)),
                    progress: None,
                    started: at,
                    finished: None,
                });
            }
            System::TaskProgress(progress) => {
                if let Some(task) = self.latest_task(progress.task_id.text()) {
                    task.progress = progress
                        .description
                        .text()
                        .map(|text| cut(text, LINE_CHARS));
                }
            }
            System::TaskNotification(end) => {
                let Some(task) = self.latest_task(end.task_id.text()) else {
                    return;
                };
                let status = end.status.text();
                task.finished = Some(Finished {
                    ended: at,
                    status: status.map(str::to_owned),
                    failure: end
                        .summary
                        .text()
                        .filter(|_| status == Some("failed"))
                        .map(keep_error),
                });
                self.trim_finished();
            }
            _ => {}
        }
    }

    fn latest_task(&mut self, id: Option<&str>) -> Option<&mut BackgroundTask> {
        let id = id?;
        self.tasks.iter_mut().rfind(|task| task.id == id)
    }

    /// Drop the oldest finished tasks, keeping all running tasks.
    fn trim_finished(&mut self) {
        let finished = self
            .tasks
            .iter()
            .filter(|task| task.finished.is_some())
            .count();
        let mut extra = finished.saturating_sub(FINISHED_TASKS);
        self.tasks.retain(|task| {
            let drop = task.finished.is_some() && extra > 0;
            extra -= usize::from(drop);
            !drop
        });
    }

    /// Name the agent that sent an event: `lead` without a parent tool call,
    /// else the name of the subagent the parent call started, or `subagent`
    /// when that call is unknown.
    fn agent_name(&self, parent: Option<&str>) -> String {
        let Some(parent) = parent else {
            return "lead".into();
        };
        self.subagents
            .get(parent)
            .and_then(|agent| agent.name.clone())
            .unwrap_or_else(|| "subagent".into())
    }

    /// Add a tool call to the history, dropping the oldest beyond
    /// [`TOOL_HISTORY`].
    fn record_tool_call(&mut self, call: ToolCall) {
        if self.recent_tools.len() == TOOL_HISTORY {
            self.recent_tools.pop_front();
        }
        self.recent_tools.push_back(call);
    }

    /// Mark the kept call with this ID as failed with `output`. A call that
    /// left the history is not shown, so its failure is dropped.
    fn record_tool_error(&mut self, id: &str, output: &str) {
        if let Some(call) = self
            .recent_tools
            .iter_mut()
            .rev()
            .find(|call| call.id.as_deref() == Some(id))
        {
            call.error = Some(keep_error(output));
        }
    }

    /// Return the model of a subagent's latest message.
    pub fn task_model(&self, task: &BackgroundTask) -> Option<&str> {
        self.subagents.get(task.call.as_deref()?)?.model.as_deref()
    }

    /// Return the newest tool calls, newest first, at most [`RECENT_TOOLS`]
    /// rows. Consecutive identical calls share a row with their count.
    pub fn tool_rows(&self) -> Vec<(&ToolCall, usize)> {
        let mut rows: Vec<(&ToolCall, usize)> = Vec::new();
        for call in self.recent_tools.iter().rev() {
            if let Some((row, count)) = rows.last_mut()
                && row.repeats(call)
            {
                *count += 1;
                continue;
            }
            if rows.len() == RECENT_TOOLS {
                break;
            }
            rows.push((call, 1));
        }
        rows
    }
}

impl Quota {
    /// Check whether the window's reset time has passed at `now`.
    pub fn has_reset(&self, now: u64) -> bool {
        self.reset.is_some_and(|reset| reset <= now)
    }
}

impl ToolCall {
    /// Check whether two calls look the same on the page: the same agent,
    /// tool and command, and neither failed.
    fn repeats(&self, other: &Self) -> bool {
        self.error.is_none()
            && other.error.is_none()
            && self.agent == other.agent
            && self.tool == other.tool
            && self.command == other.command
    }
}

/// Keep a failure's output: all of it up to [`ERROR_CHARS`] characters,
/// else its first line, cut to [`LINE_CHARS`], and its last [`ERROR_CHARS`]
/// characters.
fn keep_error(output: &str) -> String {
    let output = output.trim();
    let count = output.chars().count();
    if count <= ERROR_CHARS {
        return output.to_owned();
    }
    let first = cut(output.lines().next().unwrap_or_default(), LINE_CHARS);
    let tail: String = output.chars().skip(count - ERROR_CHARS).collect();
    format!("{first}\n…\n{tail}")
}

/// Return the first `chars` characters of `text`.
pub fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

#[cfg(test)]
#[path = "summary_tests.rs"]
mod tests;
