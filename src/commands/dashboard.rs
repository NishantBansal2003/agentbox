//! Serve a local dashboard for retained Agentbox runs.

use crate::diagnostics::Evidence;
use crate::runner::{LogEvent, TokenUsage};
use crate::sandbox::{self, ContainerInfo, SandboxError};
use clap::Args;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tiny_http::{Header, Method, Response, Server};

/// Loopback address used for both binding and validating the Host header.
const ADDRESS: &str = "127.0.0.1:8765";

/// Task selection for the live dashboard.
#[derive(Debug, Args)]
pub struct DashboardArgs {
    /// Task directory to display. Omit it to show all existing Agentbox
    /// sandboxes.
    task_dir: Option<PathBuf>,
}

/// The dashboard could not be opened or rendered.
#[derive(Debug, thiserror::Error)]
pub enum DashboardError {
    /// The task path could not be resolved or Docker inspection failed.
    #[error(transparent)]
    Run(#[from] sandbox::SandboxError),
    /// Docker could not start or the run list could not be read.
    #[error("cannot list Docker runs: {0}")]
    ListIo(#[source] io::Error),
    /// Docker returned a failure while listing runs.
    #[error("cannot list Docker runs")]
    ListFailed,
    /// The dashboard listener could not start.
    #[error("cannot serve dashboard at {ADDRESS}: {0}")]
    Listen(String),
}

/// A local view of all sandboxes or the sandbox for one task.
struct Dashboard {
    docker_filter: String,
}

/// Run activity, usage and quota data derived from retained provider logs.
#[derive(Default)]
struct RunSummary {
    evidence: Evidence,
    usage_by_model: BTreeMap<String, TokenTotals>,
    active_model: String,
    activity: String,
    retry_at: Option<u64>,
    quota_resets: BTreeMap<String, u64>,
}

/// Token totals for one model across the retained turns.
#[derive(Default, Debug, PartialEq)]
struct TokenTotals {
    input: u64,
    output: u64,
    cached: u64,
}

impl DashboardArgs {
    /// Resolve the task selection and serve the dashboard.
    ///
    /// # Errors
    ///
    /// Reports task lookup and listener setup failures.
    pub fn execute(&self) -> Result<(), DashboardError> {
        let docker_filter = match &self.task_dir {
            Some(task_dir) => format!("label=agentbox.run={}", sandbox::run_name(task_dir)?),
            None => "label=agentbox.run".into(),
        };
        Dashboard { docker_filter }.serve()
    }
}

impl Dashboard {
    /// Serve a read-only dashboard on loopback.
    ///
    /// # Errors
    ///
    /// Returns an error if the local listener is unavailable.
    fn serve(&self) -> Result<(), DashboardError> {
        let server =
            Server::http(ADDRESS).map_err(|error| DashboardError::Listen(error.to_string()))?;
        log::info!("Agentbox dashboard at http://{ADDRESS}/");
        for request in server.incoming_requests() {
            let http_response = build_dashboard_response(
                request.method(),
                request.url(),
                request.headers(),
                || {
                    self.render_page()
                        .unwrap_or_else(|error| escape_html(&error.to_string()))
                },
            );
            if let Err(error) = request.respond(http_response) {
                log::debug!("could not send dashboard response: {error}");
            }
        }
        Ok(())
    }

    /// Verify ownership before sampling logs for each retained run.
    ///
    /// # Errors
    ///
    /// Returns an error when Docker cannot list runs or cannot start an
    /// inspection.
    fn render_page(&self) -> Result<String, DashboardError> {
        let docker_listing = Command::new("docker")
            .args([
                "ps",
                "-a",
                "--no-trunc",
                "--filter",
                &self.docker_filter,
                "--format",
                r#"{{.ID}} {{.Names}} {{.Label "agentbox.run"}}"#,
            ])
            .output()
            .map_err(DashboardError::ListIo)?;
        if !docker_listing.status.success() {
            return Err(DashboardError::ListFailed);
        }
        let mut html = render_page_header();
        let mut no_runs_rendered = true;
        for row in String::from_utf8_lossy(&docker_listing.stdout).lines() {
            let Some((container_id, container_name)) = parse_owned_run(row) else {
                continue;
            };
            let Some(card_html) = render_run_card(container_id, container_name)? else {
                continue;
            };
            html.push_str(&card_html);
            no_runs_rendered = false;
        }
        if no_runs_rendered {
            html.push_str("<p>No retained runs found.</p>");
        }
        html.push_str("</main>");
        Ok(html)
    }
}

/// Render only requests for the expected local origin and avoid caching logs.
fn build_dashboard_response(
    method: &Method,
    path: &str,
    headers: &[Header],
    render_html: impl FnOnce() -> String,
) -> Response<io::Cursor<Vec<u8>>> {
    if method != &Method::Get
        || path != "/"
        || !headers
            .iter()
            .any(|header| header.field.equiv("Host") && header.value.as_str() == ADDRESS)
    {
        return Response::from_string("").with_status_code(404);
    }
    let mut http_response = Response::from_string(render_html());
    for (key, value) in [
        ("Content-Type", "text/html; charset=utf-8"),
        ("Cache-Control", "no-store"),
        (
            "Content-Security-Policy",
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
    ] {
        if let Ok(header) = Header::from_bytes(key, value) {
            http_response.add_header(header);
        }
    }
    http_response
}

/// Build the dashboard header and set the browser refresh interval.
fn render_page_header() -> String {
    // Limit how often an open dashboard polls Docker.
    const REFRESH_SECONDS: u64 = 15;
    const STYLE: &str = r"
body{font:16px/1.6 system-ui,sans-serif;background:#f4f6f8;color:#172534;margin:0}
main{max-width:960px;margin:auto;padding:4vw}
header{display:flex;align-items:baseline;justify-content:space-between;flex-wrap:wrap}
h1,h2{letter-spacing:-.035em;margin:.4rem 0}
article{background:white;border:1px solid #dae2e7;margin:20px 0;padding:24px;border-radius:14px;overflow:auto}
small,b{color:#05675e}small{font-weight:700;text-transform:uppercase;letter-spacing:.1em}
table{width:100%;text-align:right;font-variant-numeric:tabular-nums;border-collapse:collapse;margin-top:16px}
td,th{border-top:1px solid #dbe5eb;padding:10px 4px}td:first-child,th:first-child{text-align:left}
th,span,p{color:#536778;font-size:14px}
";
    format!(
        r#"<!doctype html>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="refresh" content="{REFRESH_SECONDS}">
<title>Agentbox · Runs</title>
<style>{STYLE}</style>
<main><header><h1>Agentbox runs</h1><span>Retained logs · Refreshes every {REFRESH_SECONDS} seconds</span></header>
"#
    )
}

/// Require an Agentbox name and a matching ownership label before inspection.
fn parse_owned_run(row: &str) -> Option<(&str, &str)> {
    let mut fields = row.split_whitespace();
    let [
        Some(container_id),
        Some(container_name),
        Some(owner_label),
        None,
    ] = std::array::from_fn(|_| fields.next())
    else {
        return None;
    };
    if container_name != owner_label || !container_name.starts_with("agentbox-") {
        return None;
    }
    Some((container_id, container_name))
}

/// Skip runs that fail inspection and show metadata when logs are unavailable.
///
/// # Errors
///
/// Propagates inspection I/O failures.
fn render_run_card(
    container_id: &str,
    container_name: &str,
) -> Result<Option<String>, DashboardError> {
    let mut container_info = match ContainerInfo::inspect(container_id, container_name) {
        Ok(info) => info,
        Err(SandboxError::Docker(_) | SandboxError::Metadata) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if container_info.title.is_empty() {
        container_name.clone_into(&mut container_info.title);
    }
    let summary = RunSummary::from_container_logs(&container_info.id).unwrap_or_else(|error| {
        log::debug!(
            "cannot read logs for container {}: {error}",
            container_info.id
        );
        RunSummary {
            activity: "logs unavailable".into(),
            ..RunSummary::default()
        }
    });
    Ok(Some(summary.render_card(&container_info)))
}

impl RunSummary {
    /// Summarize logs one line at a time to avoid buffering the transcript.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker or its output stream fails.
    fn from_container_logs(container_id: &str) -> io::Result<Self> {
        let mut child = Command::new("docker")
            .args(["logs", container_id])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut summary = Self::default();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing log stream"))?;
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? != 0 {
            if let Some(log_event) = LogEvent::parse(&line) {
                summary.record_event(&log_event);
            }
            line.clear();
        }
        if !child.wait()?.success() {
            return Err(io::Error::other("logs unavailable"));
        }
        Ok(summary)
    }

    /// Fold a supervisor update or provider event into the run summary.
    fn record_event(&mut self, log_event: &LogEvent) {
        self.evidence.record_log_event(log_event);
        if let Some(phase) = log_event.supervisor_phase() {
            phase.clone_into(&mut self.activity);
            self.retry_at = log_event.until;
            if phase == "running" {
                self.active_model.clear();
            }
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

    /// Render one run from inspected Docker state and retained log evidence.
    fn render_card(&self, container: &ContainerInfo) -> String {
        let mut html = format!(
            "<article><small>{}</small><h2>{}</h2><b>{}</b> · {}",
            escape_html(&container.agent),
            escape_html(&container.title),
            escape_html(container.state.phase()),
            escape_html(&self.activity)
        );
        if let Some(until) = self.retry_at {
            html.push_str(" · retry at ");
            html.push_str(&format_deadline(until));
        }
        let _ = write!(
            html,
            "<p>Container <code>{}</code></p>",
            escape_html(&container.id)
        );
        if let Some(start) = &container.state.started_at {
            let _ = write!(html, "<p>Started {}</p>", escape_html(start));
        }
        if container.state.is_exited() {
            if let Some(finish) = &container.state.finished_at {
                let _ = write!(html, "<p>Finished {}</p>", escape_html(finish));
            }
            if let Some(code) = container.state.exit_code {
                let _ = write!(html, "<p>Exit code {code}</p>");
            }
        }
        if let Some(error) = container
            .state
            .error
            .as_deref()
            .filter(|error| !error.is_empty())
        {
            let _ = write!(html, "<p>Docker error {}</p>", escape_html(error));
        }
        if let Some(problem) = self.evidence.last_problem() {
            let _ = write!(
                html,
                "<p>Last reported issue: {}</p>",
                escape_html(&problem)
            );
        }
        for (window, reset) in &self.quota_resets {
            let _ = write!(
                html,
                "<p>{} reset {}</p>",
                escape_html(window),
                format_deadline(*reset)
            );
        }
        if self.usage_by_model.is_empty() {
            html.push_str("<p>Waiting for reported token usage</p>");
        } else {
            html.push_str(
                "<table><tr><th>Model</th><th>Input</th><th>Output</th><th>Cached reads</th></tr>",
            );
            for (model, tokens) in &self.usage_by_model {
                let label = if model.is_empty() {
                    "Unspecified"
                } else {
                    model
                };
                let _ = write!(
                    html,
                    "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    escape_html(label),
                    tokens.input,
                    tokens.output,
                    tokens.cached
                );
            }
            html.push_str("</table>");
        }
        html.push_str("</article>");
        html
    }
}

/// Escape text inserted into HTML element bodies.
fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Show reset time in Unix seconds with a countdown that stops at zero.
fn format_deadline(deadline: u64) -> String {
    let remaining = deadline.saturating_sub(
        std::time::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_secs(),
    );
    format!("{deadline} ({}m {}s left)", remaining / 60, remaining % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn parse_live_dashboard() {
        for expected in [None, Some("run")] {
            let args = ["agentbox", "dashboard"].into_iter().chain(expected);
            let Commands::Dashboard(DashboardArgs { task_dir }) =
                Cli::try_parse_from(args).unwrap().command
            else {
                panic!("dashboard must select the dashboard");
            };
            assert_eq!(task_dir, expected.map(PathBuf::from));
        }
    }

    #[test]
    fn build_dashboard_response_checks_request() {
        fn allowed(method: &Method, path: &str, headers: &[Header]) -> bool {
            build_dashboard_response(method, path, headers, String::new)
                .status_code()
                .0
                == 200
        }
        let headers = [Header::from_bytes("Host", ADDRESS).unwrap()];
        assert!(allowed(&Method::Get, "/", &headers));
        assert!(!allowed(&Method::Post, "/", &headers));
        assert!(!allowed(&Method::Get, "/file", &headers));
        assert!(!allowed(&Method::Get, "/", &[]));
        for (key, value) in [("Host", "other"), ("Referer", ADDRESS)] {
            let header = Header::from_bytes(key, value).unwrap();
            assert!(!allowed(&Method::Get, "/", &[header]));
        }
    }

    #[test]
    fn parse_owned_run_rejects_non_agentbox_name() {
        assert_eq!(parse_owned_run("id other other"), None);
    }

    #[test]
    fn record_event_accumulates_provider_totals() {
        let mut summary = RunSummary::default();
        summary.record_event(
            &serde_json::from_str(r#"{"type":"assistant","usage":{"input_tokens":100}}"#).unwrap(),
        );
        summary.record_event(
            &serde_json::from_str(
                r#"{"type":"result","modelUsage":{"one":{"inputTokens":3,
            "outputTokens":7,"cacheReadInputTokens":2}},"usage":{"input_tokens":3}}"#,
            )
            .unwrap(),
        );
        summary.record_event(&serde_json::from_str(r#"{"type":"system","model":"one"}"#).unwrap());
        summary.record_event(
            &serde_json::from_str(
                r#"{"type":"result","usage":{"input_tokens":4,
            "output_tokens":1,"cache_read_input_tokens":7}}"#,
            )
            .unwrap(),
        );
        summary.record_event(
            &serde_json::from_str(r#"{"type":"agentbox","agentbox":"running"}"#).unwrap(),
        );
        summary.record_event(
            &serde_json::from_str(
                r#"{"type":"turn.completed","usage":{"input_tokens":8,
            "output_tokens":4,"cached_input_tokens":6}}"#,
            )
            .unwrap(),
        );
        assert_eq!(summary.usage_by_model.len(), 2);
        assert_eq!(
            summary.usage_by_model["one"],
            TokenTotals {
                input: 7,
                output: 8,
                cached: 9
            }
        );
        assert_eq!(
            summary.usage_by_model[""],
            TokenTotals {
                input: 8,
                output: 4,
                cached: 6
            }
        );
        let html = summary.render_card(&inspected_container("run", "codex"));
        assert!(html.contains("<td>Unspecified</td><td>8</td><td>4</td><td>6</td>"));
    }

    #[test]
    fn render_card_escapes_activity_and_shows_reset() {
        let mut summary = RunSummary::default();
        summary.record_event(
            &serde_json::from_str(
                r#"{"type":"rate_limit_event","rate_limit_info":{
            "rateLimitType":"weekly","resetsAt":42}}"#,
            )
            .unwrap(),
        );
        summary.record_event(
            &serde_json::from_str(r#"{"agentbox":"waiting_for_limit","until":162}"#).unwrap(),
        );
        let html = summary.render_card(&inspected_container("<run>", "A&B"));
        assert!(html.contains("&lt;run&gt;"));
        assert!(html.contains("A&amp;B"));
        assert!(html.contains("weekly reset 42"));
        assert!(html.contains("retry at 162"));
        summary.record_event(&serde_json::from_str(r#"{"agentbox":"running"}"#).unwrap());
        summary.record_event(
            &serde_json::from_str(r#"{"type":"item.started","item":{"type":"<script>"}}"#).unwrap(),
        );
        let html = summary.render_card(&inspected_container("run", "codex"));
        assert!(!html.contains("retry at"));
        assert!(html.contains("&lt;script&gt;"));
        summary.record_event(
            &serde_json::from_str(
                r#"{"type":"assistant","message":{"content":[{"name":"Read"}]}}"#,
            )
            .unwrap(),
        );
        assert_eq!(summary.activity, "Read");
        for line in [
            r#"{"type":"result","usage":"invalid"}"#,
            r#"{"type":"result","usage":[500]}"#,
        ] {
            summary.record_event(&serde_json::from_str(line).unwrap());
        }
        assert!(summary.usage_by_model.is_empty());
    }

    fn inspected_container(title: &str, agent: &str) -> ContainerInfo {
        let mut container: ContainerInfo = serde_json::from_str(
            r#"{"id":"run-id","owner":"run","title":"","agent":"","state":{"Status":"running"}}"#,
        )
        .unwrap();
        container.title = title.into();
        container.agent = agent.into();
        container
    }
}
