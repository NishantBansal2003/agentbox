//! Serve a local dashboard for retained Gondolin runs.

use super::CommandError;
use crate::runner::{LogEvent, TokenUsage};
use crate::runs::{self, RunState, Status};
use clap::Args;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use tiny_http::{Header, Method, Response, Server};

/// Loopback address the dashboard serves. Requests must name it in their
/// `Host` header, which stops other sites from reading the page through DNS
/// rebinding.
const ADDRESS: &str = "127.0.0.1:8765";

/// Task selection for the live dashboard.
#[derive(Debug, Args)]
pub struct DashboardArgs {
    /// Task directory to display. Omit it to show all existing Agentbox
    /// sandboxes.
    task_dir: Option<PathBuf>,
}

/// The dashboard could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum DashboardError {
    /// Underlying listener startup error, rendered as text by the HTTP server.
    #[error("cannot serve dashboard at {ADDRESS}: {0}")]
    Listen(String),
}

/// Model usage and latest activity reconstructed from a task's retained log.
#[derive(Default)]
struct RunSummary {
    /// Cumulative token counts grouped by model name.
    usage_by_model: BTreeMap<String, TokenTotals>,
    /// Session model used when a turn reports usage without naming a model.
    active_model: String,
    /// Latest supervisor phase or provider activity rendered on the page.
    activity: String,
    /// Next retry reported by the supervisor, in Unix seconds.
    retry_at: Option<u64>,
    /// Latest reset time in Unix seconds, keyed by provider quota window.
    quota_resets: BTreeMap<String, u64>,
}

/// A run summary and the log offset it has read up to.
#[derive(Default)]
struct LogSummary {
    /// Byte offset just past the last complete line already summarized.
    offset: u64,
    /// Totals and activity from the lines before `offset`.
    summary: RunSummary,
}

/// Provider-reported totals accumulated for one model.
#[derive(Default)]
struct TokenTotals {
    /// Sum of input token counts across recorded turns.
    input: u64,
    /// Sum of output token counts across recorded turns.
    output: u64,
    /// Sum of cached input reads, shown as a separate column.
    cached: u64,
}

impl DashboardArgs {
    /// Serve retained VM status on host loopback.
    ///
    /// # Errors
    /// Reports an unavailable task or listener startup failure.
    pub fn execute(&self) -> Result<(), CommandError> {
        if let Some(task) = &self.task_dir {
            Status::read(task)?;
        }
        let server =
            Server::http(ADDRESS).map_err(|err| DashboardError::Listen(err.to_string()))?;
        // Keep each task's summary between refreshes and read only new lines.
        let mut summaries = HashMap::new();
        for request in server.incoming_requests() {
            let same_host = request
                .headers()
                .iter()
                .any(|header| header.field.equiv("Host") && header.value.as_str() == ADDRESS);
            if !same_host || request.method() != &Method::Get || request.url() != "/" {
                let _ = request.respond(Response::empty(404));
                continue;
            }
            let page = render(self.task_dir.as_ref(), &mut summaries);
            let status = if page.is_ok() { 200 } else { 500 };
            let html = page.unwrap_or_else(|err| format!("<p>{}</p>", escape(&err.to_string())));
            let mut response = Response::from_string(html).with_status_code(status);
            if let Ok(header) = Header::from_bytes("Content-Type", "text/html; charset=utf-8") {
                response.add_header(header);
            }
            let _ = request.respond(response);
        }
        Ok(())
    }
}

/// Render the page for one task or every registered task.
///
/// # Errors
///
/// Reports an unreadable run registry.
fn render(
    task: Option<&PathBuf>,
    summaries: &mut HashMap<PathBuf, LogSummary>,
) -> Result<String, CommandError> {
    let tasks = task.map_or_else(runs::registered_tasks, |task| Ok(vec![task.clone()]))?;
    let mut html = String::from(
        "<!doctype html><meta charset=utf-8><meta http-equiv=refresh content=3><title>Agentbox</title><h1>Agentbox</h1>",
    );
    if tasks.is_empty() {
        html.push_str("<p>No retained runs.</p>");
    }
    for task in tasks {
        let mut status = Vec::new();
        let summary =
            match Status::read(&task).and_then(|status_now| status_now.write(false, &mut status)) {
                Ok(()) => String::from_utf8_lossy(&status).into_owned(),
                Err(err) => err.to_string(),
            };
        let _ = write!(
            html,
            "<section><h2>{}</h2><pre>{}</pre></section>",
            escape(&task.to_string_lossy()),
            escape(&summary)
        );
        let Ok(log) = RunState::of_task(&task).and_then(|state| state.open_log()) else {
            continue;
        };
        let entry = summaries.entry(task).or_default();
        if entry.update(log).is_ok() {
            entry.summary.render(&mut html);
        }
    }
    Ok(html)
}

impl LogSummary {
    /// Summarize the complete lines added since the last update. A shorter
    /// log was restarted, so the summary starts again.
    ///
    /// # Errors
    ///
    /// Reports a log that cannot be read.
    fn update(&mut self, mut log: File) -> io::Result<()> {
        if log.metadata()?.len() < self.offset {
            *self = Self::default();
        }
        log.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        log.read_to_end(&mut bytes)?;
        // Leave a partial last line for the next update.
        let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(());
        };
        for line in bytes[..end].split(|byte| *byte == b'\n') {
            if let Some(event) = LogEvent::parse(line) {
                self.summary.record_event(&event);
            }
        }
        self.offset += u64::try_from(end + 1).expect("a read buffer length fits in u64");
        Ok(())
    }
}

impl RunSummary {
    /// Fold a supervisor update or provider event into the run summary.
    fn record_event(&mut self, log_event: &LogEvent) {
        if let Some(phase) = log_event.supervisor_phase() {
            phase.clone_into(&mut self.activity);
            self.retry_at = log_event.until;
            if phase == "running" {
                self.active_model.clear();
            }
            return;
        }
        if !log_event.is_provider_event() {
            return;
        }
        match log_event.event_type.as_deref() {
            Some("rate_limit_event") => self.record_quota_reset(log_event),
            Some("result" | "turn.completed") => {
                self.record_turn_usage(log_event);
                self.activity = "turn ended".into();
            }
            Some("system" | "thread.started") => {
                log_event
                    .model
                    .as_deref()
                    .unwrap_or_default()
                    .clone_into(&mut self.active_model);
                self.activity = "session started".into();
            }
            Some("item.started" | "item.completed") => {
                self.activity = log_event.item_type().unwrap_or("working").into();
            }
            Some("assistant") => {
                self.activity = log_event.assistant_tool().unwrap_or("responding").into();
            }
            _ => {}
        }
    }

    /// Remember the latest reset time of a quota window.
    fn record_quota_reset(&mut self, log_event: &LogEvent) {
        let Some(rate_limit) = &log_event.rate_limit_info else {
            return;
        };
        let Some(reset) = rate_limit.reset_timestamp() else {
            return;
        };
        let window = rate_limit.window.as_deref().unwrap_or("quota");
        self.quota_resets.insert(window.to_owned(), reset);
    }

    /// Add a finished turn's usage, preferring per-model totals so the turn
    /// is not counted twice.
    fn record_turn_usage(&mut self, log_event: &LogEvent) {
        let mut model_usage = log_event.usage_by_model().peekable();
        if model_usage.peek().is_some() {
            for (model, usage) in model_usage {
                self.add_token_usage(model.to_owned(), usage);
            }
            return;
        }
        let Some(usage) = &log_event.usage else {
            return;
        };
        let model = log_event
            .model
            .clone()
            .unwrap_or_else(|| self.active_model.clone());
        self.add_token_usage(model, Some(usage));
    }

    /// Add a turn's usage to the totals for its model.
    fn add_token_usage(&mut self, model: String, usage: Option<&TokenUsage>) {
        let totals = self.usage_by_model.entry(model).or_default();
        if let Some(usage) = usage {
            let (input, output, cached) = usage.counts();
            totals.input = totals.input.saturating_add(input);
            totals.output = totals.output.saturating_add(output);
            totals.cached = totals.cached.saturating_add(cached);
        }
    }

    /// Append the activity, retry and quota times, and token table as HTML.
    fn render(&self, html: &mut String) {
        let _ = write!(html, "<p>Activity: {}</p>", escape(&self.activity));
        if let Some(timestamp) = self.retry_at {
            let _ = write!(html, "<p>Retry at {timestamp}</p>");
        }
        for (window, reset) in &self.quota_resets {
            let _ = write!(html, "<p>{} reset {reset}</p>", escape(window));
        }
        if !self.usage_by_model.is_empty() {
            html.push_str(
                "<table><tr><th>Model</th><th>Input</th><th>Output</th><th>Cached reads</th></tr>",
            );
            for (model, totals) in &self.usage_by_model {
                let _ = write!(
                    html,
                    "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    escape(model),
                    totals.input,
                    totals.output,
                    totals.cached
                );
            }
            html.push_str("</table>");
        }
    }
}

/// Escape text for an HTML element body. The page never puts log text in an
/// attribute, so quotes need no escaping.
fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    const TURN: &[u8] =
        br#"{"type":"turn.completed","model":"m","usage":{"input_tokens":5,"output_tokens":2}}"#;

    #[test]
    fn update_counts_each_line_once() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let mut summary = LogSummary::default();
        for _ in 0..2 {
            log.as_file().write_all(TURN).unwrap();
            log.as_file().write_all(b"\n").unwrap();
            summary.update(log.reopen().unwrap()).unwrap();
        }
        assert_eq!(summary.summary.usage_by_model["m"].input, 10);
    }

    #[test]
    fn update_waits_for_a_complete_line() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let mut summary = LogSummary::default();
        log.as_file().write_all(TURN).unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
        assert!(summary.summary.usage_by_model.is_empty());
        assert_eq!(summary.offset, 0);
        log.as_file().write_all(b"\n").unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
        assert_eq!(summary.summary.usage_by_model["m"].input, 5);
        assert_eq!(summary.offset, u64::try_from(TURN.len() + 1).unwrap());
    }

    #[test]
    fn update_restarts_after_truncation() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let mut summary = LogSummary::default();
        log.as_file()
            .write_all(&[TURN, b"\n", TURN, b"\n"].concat())
            .unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
        log.as_file().set_len(0).unwrap();
        let mut file = log.reopen().unwrap();
        file.write_all(&[TURN, b"\n"].concat()).unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
        assert_eq!(summary.summary.usage_by_model["m"].input, 5);
    }
}
