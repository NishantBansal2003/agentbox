//! Serve a local dashboard for retained Gondolin runs.

use super::{CommandError, exec};
use crate::runner::{LogEvent, TokenUsage};
use clap::Args;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use tiny_http::{Header, Method, Response, Server};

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
            exec::health(task, true, std::io::sink())?;
        }
        let server =
            Server::http(ADDRESS).map_err(|err| DashboardError::Listen(err.to_string()))?;
        for request in server.incoming_requests() {
            let same_host = request
                .headers()
                .iter()
                .any(|header| header.field.equiv("Host") && header.value.as_str() == ADDRESS);
            if !same_host || request.method() != &Method::Get || request.url() != "/" {
                let _ = request.respond(Response::empty(404));
                continue;
            }
            let page = render(self.task_dir.as_ref());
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

fn render(task: Option<&PathBuf>) -> Result<String, CommandError> {
    let tasks = task.map_or_else(exec::registered_tasks, |task| Ok(vec![task.clone()]))?;
    let mut html = String::from(
        "<!doctype html><meta charset=utf-8><meta http-equiv=refresh content=3><title>Agentbox</title><h1>Agentbox</h1>",
    );
    if tasks.is_empty() {
        html.push_str("<p>No retained runs.</p>");
    }
    for task in tasks {
        let mut status = Vec::new();
        let summary = match exec::health(&task, false, &mut status) {
            Ok(()) => String::from_utf8_lossy(&status).into_owned(),
            Err(err) => err.to_string(),
        };
        let _ = write!(
            html,
            "<section><h2>{}</h2><pre>{}</pre></section>",
            escape(&task.to_string_lossy()),
            escape(&summary)
        );
        if let Ok(summary) = RunSummary::from_log(&task) {
            summary.render(&mut html);
        }
    }
    Ok(html)
}

impl RunSummary {
    fn from_log(task: &Path) -> Result<Self, CommandError> {
        let mut reader = BufReader::new(exec::open_log(task)?);
        let mut summary = Self::default();
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).map_err(log_error)? != 0 {
            if let Some(event) = LogEvent::parse(&line) {
                summary.record_event(&event);
            }
            line.clear();
        }
        Ok(summary)
    }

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
            Some("rate_limit_event") => {
                if let Some(rate_limit) = &log_event.rate_limit_info
                    && let Some(reset) = rate_limit.reset_timestamp()
                {
                    let window = rate_limit.window.as_deref().unwrap_or("quota");
                    self.quota_resets.insert(window.to_owned(), reset);
                }
            }
            Some("result" | "turn.completed") => {
                // Prefer per-model usage to avoid counting the turn twice.
                let mut model_usage = log_event.usage_by_model().peekable();
                if model_usage.peek().is_some() {
                    for (model, usage) in model_usage {
                        self.add_token_usage(model.to_owned(), usage);
                    }
                } else if let Some(usage) = &log_event.usage {
                    let model = log_event
                        .model
                        .clone()
                        .unwrap_or_else(|| self.active_model.clone());
                    self.add_token_usage(model, Some(usage));
                }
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

fn log_error(err: io::Error) -> exec::GondolinError {
    exec::GondolinError::State(err)
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
