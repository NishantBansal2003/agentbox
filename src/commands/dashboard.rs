//! Live and snapshot run dashboards.

use crate::diagnostics::Evidence;
use crate::sandbox::{self, ContainerInfo, SandboxError};
use clap::Args;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tiny_http::{Header, Method, Response, Server};

/// Loopback address used for both binding and validating the Host header.
const ADDRESS: &str = "127.0.0.1:8765";

/// Live and snapshot run dashboards.
#[derive(Debug, Args)]
pub struct DashboardArgs {
    /// Task directory to display. Omit it to show all existing Agentbox
    /// sandboxes.
    task_dir: Option<PathBuf>,
    /// Print an HTML snapshot and exit.
    #[arg(long)]
    once: bool,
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
    filter: String,
}

/// Run activity, usage and quota data derived from retained provider logs.
#[derive(Default)]
struct Summary {
    evidence: Evidence,
    models: BTreeMap<String, Tokens>,
    model: String,
    activity: String,
    until: Option<u64>,
    windows: BTreeMap<String, u64>,
}

/// Token totals for one model across the retained turns.
#[derive(Default, Debug, PartialEq)]
struct Tokens {
    input: u64,
    output: u64,
    cached: u64,
}

impl DashboardArgs {
    /// Serve the dashboard or print a single snapshot.
    ///
    /// # Errors
    ///
    /// Reports task lookup, page generation and listener setup failures.
    ///
    /// # Panics
    ///
    /// Panics if the snapshot cannot be written to stdout.
    pub fn execute(&self) -> Result<(), DashboardError> {
        let dashboard = Dashboard::new(self.task_dir.as_deref())?;
        if self.once {
            dashboard.print_snapshot()
        } else {
            dashboard.serve()
        }
    }
}

impl Dashboard {
    /// Build the Docker filter for the requested task directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the task directory cannot be resolved.
    fn new(task_dir: Option<&Path>) -> Result<Self, DashboardError> {
        let name = task_dir.map(sandbox::run_name).transpose()?;
        let filter = name.map_or_else(
            || "label=agentbox.run".into(),
            |name| format!("label=agentbox.run={name}"),
        );
        Ok(Self { filter })
    }

    /// Print one HTML snapshot of the selected sandboxes.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker cannot list or inspect runs.
    ///
    /// # Panics
    ///
    /// Panics if stdout cannot be written.
    fn print_snapshot(&self) -> Result<(), DashboardError> {
        println!("{}", self.page(true)?);
        Ok(())
    }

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
            let response = response(request.method(), request.url(), request.headers(), || {
                self.page(false).unwrap_or_else(|e| escape(&e.to_string()))
            });
            if let Err(error) = request.respond(response) {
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
    fn page(&self, once: bool) -> Result<String, DashboardError> {
        let list = Command::new("docker")
            .args([
                "ps",
                "-a",
                "--no-trunc",
                "--filter",
                &self.filter,
                "--format",
                r#"{{.ID}} {{.Names}} {{.Label "agentbox.run"}}"#,
            ])
            .output()
            .map_err(DashboardError::ListIo)?;
        if !list.status.success() {
            return Err(DashboardError::ListFailed);
        }
        let mut html = header(once);
        let mut empty = true;
        for row in String::from_utf8_lossy(&list.stdout).lines() {
            let Some((id, container)) = owned_run(row) else {
                continue;
            };
            let Some(article) = run_card(id, container)? else {
                continue;
            };
            html.push_str(&article);
            empty = false;
        }
        if empty {
            html.push_str("<p>No retained runs found.</p>");
        }
        html.push_str("</main>");
        Ok(html)
    }
}

/// Render only requests for the expected local origin and avoid caching logs.
fn response(
    method: &Method,
    path: &str,
    headers: &[Header],
    render: impl FnOnce() -> String,
) -> Response<io::Cursor<Vec<u8>>> {
    if method != &Method::Get
        || path != "/"
        || !headers
            .iter()
            .any(|h| h.field.equiv("Host") && h.value.as_str() == ADDRESS)
    {
        return Response::from_string("").with_status_code(404);
    }
    let mut response = Response::from_string(render());
    for (key, value) in [
        ("Content-Type", "text/html; charset=utf-8"),
        ("Cache-Control", "no-store"),
        (
            "Content-Security-Policy",
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
    ] {
        if let Ok(header) = Header::from_bytes(key, value) {
            response.add_header(header);
        }
    }
    response
}

/// Add browser refresh only to the live page.
fn header(once: bool) -> String {
    // Limit how often an open dashboard polls Docker.
    const REFRESH_SECONDS: u64 = 15;
    // Embed styles so a saved snapshot can be opened on its own.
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
    let (refresh, label) = if once {
        (String::new(), "Snapshot".to_owned())
    } else {
        (
            format!(r#"<meta http-equiv="refresh" content="{REFRESH_SECONDS}">"#),
            format!("Refreshes every {REFRESH_SECONDS} seconds"),
        )
    };
    format!(
        r#"<!doctype html>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
{refresh}
<title>Agentbox · Runs</title>
<style>{STYLE}</style>
<main><header><h1>Agentbox runs</h1><span>Retained logs · {label}</span></header>
"#
    )
}

/// Require an Agentbox name and a matching ownership label before inspection.
fn owned_run(row: &str) -> Option<(&str, &str)> {
    let mut fields = row.split_whitespace();
    let [Some(id), Some(container), Some(label), None] = std::array::from_fn(|_| fields.next())
    else {
        return None;
    };
    if container != label || !container.starts_with("agentbox-") {
        return None;
    }
    Some((id, container))
}

/// Skip runs that fail inspection and show metadata when logs are unavailable.
///
/// # Errors
///
/// Propagates inspection I/O failures.
fn run_card(id: &str, container: &str) -> Result<Option<String>, DashboardError> {
    let mut info = match ContainerInfo::inspect(id, container) {
        Ok(info) => info,
        Err(SandboxError::Docker(_) | SandboxError::Metadata) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if info.title.is_empty() {
        container.clone_into(&mut info.title);
    }
    let data = Summary::load(&info.id).unwrap_or_else(|error| {
        log::debug!("cannot read logs for container {}: {error}", info.id);
        Summary {
            activity: "logs unavailable".into(),
            ..Summary::default()
        }
    });
    Ok(Some(data.card(&info)))
}

impl Summary {
    /// Summarize logs one line at a time to avoid buffering the transcript.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker or its output stream fails.
    fn load(id: &str) -> io::Result<Self> {
        let mut child = Command::new("docker")
            .args(["logs", id])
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
            if let Ok(event) = serde_json::from_slice(&line) {
                summary.event(&event);
            }
            line.clear();
        }
        if !child.wait()?.success() {
            return Err(io::Error::other("logs unavailable"));
        }
        Ok(summary)
    }

    /// Fold a supervisor update or provider event into the run summary.
    fn event(&mut self, e: &Value) {
        self.evidence.observe(e);
        if let Some(phase) = e["agentbox"].as_str() {
            phase.clone_into(&mut self.activity);
            self.until = e["until"].as_u64();
            if phase == "running" {
                self.model.clear();
            }
            return;
        }
        match e["type"].as_str() {
            Some("rate_limit_event") => {
                let info = &e["rate_limit_info"];
                if let Some(reset) = info["resetsAt"].as_u64() {
                    let window = info["rateLimitType"].as_str().unwrap_or("quota");
                    self.windows.insert(window.to_owned(), reset);
                }
            }
            Some("result" | "turn.completed") => {
                // Prefer per-model usage to avoid counting the turn twice.
                if let Some(models) = e["modelUsage"].as_object().filter(|m| !m.is_empty()) {
                    for (model, usage) in models {
                        self.add(model.clone(), usage);
                    }
                } else if e["usage"].is_object() {
                    let model = e["model"].as_str().unwrap_or(&self.model);
                    self.add(model.to_owned(), &e["usage"]);
                }
                self.activity = "turn ended".into();
            }
            Some("system" | "thread.started") => {
                e["model"]
                    .as_str()
                    .unwrap_or_default()
                    .clone_into(&mut self.model);
                self.activity = "session started".into();
            }
            Some("item.started" | "item.completed") => {
                self.activity = e["item"]["type"].as_str().unwrap_or("working").into();
            }
            Some("assistant") => {
                self.activity = e
                    .pointer("/message/content/0/name")
                    .and_then(Value::as_str)
                    .unwrap_or("responding")
                    .into();
            }
            _ => {}
        }
    }

    /// Normalize provider field names before adding a turn's usage.
    fn add(&mut self, model: String, usage: &Value) {
        let count = |names: &[&str]| {
            names
                .iter()
                .find_map(|key| usage[*key].as_u64())
                .unwrap_or(0)
        };
        let totals = self.models.entry(model).or_default();
        totals.input = totals
            .input
            .saturating_add(count(&["input_tokens", "inputTokens"]));
        totals.output = totals
            .output
            .saturating_add(count(&["output_tokens", "outputTokens"]));
        totals.cached = totals.cached.saturating_add(count(&[
            "cached_input_tokens",
            "cache_read_input_tokens",
            "cacheReadInputTokens",
        ]));
    }

    /// Render one run from inspected Docker state and retained log evidence.
    fn card(&self, container: &ContainerInfo) -> String {
        let mut html = format!(
            "<article><small>{}</small><h2>{}</h2><b>{}</b> · {}",
            escape(&container.agent),
            escape(&container.title),
            escape(container.state.phase()),
            escape(&self.activity)
        );
        if let Some(until) = self.until {
            html.push_str(" · retry at ");
            html.push_str(&timestamp(until));
        }
        let _ = write!(
            html,
            "<p>Container <code>{}</code></p>",
            escape(&container.id)
        );
        if let Some(start) = &container.state.started_at {
            let _ = write!(html, "<p>Started {}</p>", escape(start));
        }
        if container.state.is_exited() {
            if let Some(finish) = &container.state.finished_at {
                let _ = write!(html, "<p>Finished {}</p>", escape(finish));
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
            let _ = write!(html, "<p>Docker error {}</p>", escape(error));
        }
        if let Some(problem) = self.evidence.last_problem() {
            let _ = write!(html, "<p>Last reported issue: {}</p>", escape(&problem));
        }
        for (window, reset) in &self.windows {
            let _ = write!(
                html,
                "<p>{} reset {}</p>",
                escape(window),
                timestamp(*reset)
            );
        }
        if self.models.is_empty() {
            html.push_str("<p>Waiting for reported token usage</p>");
        } else {
            html.push_str(
                "<table><tr><th>Model</th><th>Input</th><th>Output</th><th>Cached reads</th></tr>",
            );
            for (model, tokens) in &self.models {
                let label = if model.is_empty() {
                    "Unspecified"
                } else {
                    model
                };
                let _ = write!(
                    html,
                    "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    escape(label),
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
fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Show reset time in Unix seconds with a countdown that stops at zero.
fn timestamp(epoch: u64) -> String {
    let remaining = epoch.saturating_sub(
        std::time::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_secs(),
    );
    format!("{epoch} ({}m {}s left)", remaining / 60, remaining % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Commands};
    use clap::Parser;
    use serde_json::json;

    #[test]
    fn parse_live_dashboard() {
        for expected in [None, Some("run")] {
            let args = ["agentbox", "dashboard"].into_iter().chain(expected);
            let Commands::Dashboard(DashboardArgs { task_dir, once }) =
                Cli::try_parse_from(args).unwrap().command
            else {
                panic!("dashboard must select the dashboard");
            };
            assert!(!once);
            assert_eq!(task_dir, expected.map(PathBuf::from));
        }
    }

    #[test]
    fn response_dashboard_requests() {
        fn allowed(method: &Method, path: &str, headers: &[Header]) -> bool {
            response(method, path, headers, String::new).status_code().0 == 200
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
    fn header_refresh_policy() {
        let live = header(false);
        assert!(live.contains(r#"<meta http-equiv="refresh" content="15">"#));
        assert!(live.contains("Retained logs · Refreshes every 15 seconds"));
        let snapshot = header(true);
        assert!(!snapshot.contains("http-equiv"));
        assert!(snapshot.contains("Retained logs · Snapshot"));
    }

    #[test]
    fn owned_run_rejects_matching_label_on_non_agentbox_name() {
        assert_eq!(owned_run("id other other"), None);
    }

    #[test]
    fn event_provider_totals() {
        let mut data = Summary::default();
        data.event(&json!({"type":"assistant","usage":{"input_tokens":100}}));
        data.event(
            &json!({"type":"result","modelUsage":{"one":{"inputTokens":3,
            "outputTokens":7,"cacheReadInputTokens":2}},"usage":{"input_tokens":3}}),
        );
        data.event(&json!({"type":"system","model":"one"}));
        data.event(&json!({"type":"result","usage":{"input_tokens":4,
            "output_tokens":1,"cache_read_input_tokens":7}}));
        data.event(&json!({"type":"agentbox","agentbox":"running"}));
        data.event(&json!({"type":"turn.completed","usage":{"input_tokens":8,
            "output_tokens":4,"cached_input_tokens":6}}));
        assert_eq!(data.models.len(), 2);
        assert_eq!(
            data.models["one"],
            Tokens {
                input: 7,
                output: 8,
                cached: 9
            }
        );
        assert_eq!(
            data.models[""],
            Tokens {
                input: 8,
                output: 4,
                cached: 6
            }
        );
        let html = data.card(&inspected_container("run", "codex"));
        assert!(html.contains("<td>Unspecified</td><td>8</td><td>4</td><td>6</td>"));
    }

    #[test]
    fn card_escaped_activity_and_reset() {
        let mut data = Summary::default();
        data.event(&json!({"type":"rate_limit_event","rate_limit_info":{
            "rateLimitType":"weekly","resetsAt":42}}));
        data.event(&json!({"agentbox":"waiting_for_limit","until":162}));
        let html = data.card(&inspected_container("<run>", "A&B"));
        assert!(html.contains("&lt;run&gt;"));
        assert!(html.contains("A&amp;B"));
        assert!(html.contains("weekly reset 42"));
        assert!(html.contains("retry at 162"));
        data.event(&json!({"agentbox":"running"}));
        data.event(&json!({"type":"item.started","item":{"type":"<script>"}}));
        let html = data.card(&inspected_container("run", "codex"));
        assert!(!html.contains("retry at"));
        assert!(html.contains("&lt;script&gt;"));
        data.event(&json!({"type":"assistant","message":{"content":[{"name":"Read"}]}}));
        assert_eq!(data.activity, "Read");
        data.event(&json!({"type":"result","usage":"invalid"}));
        assert!(data.models.is_empty());
    }

    fn inspected_container(title: &str, agent: &str) -> ContainerInfo {
        serde_json::from_value(json!({
            "id": "run-id",
            "owner": "run",
            "title": title,
            "agent": agent,
            "state": {"Status": "running"}
        }))
        .unwrap()
    }
}
