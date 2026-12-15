//! Local read-only dashboard built from retained Docker events.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;
use tiny_http::{Header, Method, Response, Server};

use crate::sandbox;

/// Only serve local requests addressed to the dashboard itself.
const ADDRESS: &str = "127.0.0.1:8765";

#[derive(Default, Debug, PartialEq)]
struct Tokens {
    input: u64,
    output: u64,
    cached: u64,
}

#[derive(Default)]
struct Summary {
    models: BTreeMap<String, Tokens>,
    model: String,
    activity: String,
    until: Option<u64>,
    windows: BTreeMap<String, u64>,
}

impl Summary {
    fn event(&mut self, e: &Value) {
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
                // Claude's per-model totals and aggregate usage cover the same turn.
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
}

/// Stream logs so the full transcript never has to live in memory.
///
/// # Errors
///
/// Returns an error if Docker or its output stream fails.
fn summary(id: &str) -> io::Result<Summary> {
    let mut child = Command::new("docker")
        .args(["logs", id])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut summary = Summary::default();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing log stream"))?;
    for line in BufReader::new(stdout).split(b'\n') {
        if let Ok(event) = serde_json::from_slice(&line?) {
            summary.event(&event);
        }
    }
    if !child.wait()?.success() {
        return Err(io::Error::other("logs unavailable"));
    }
    Ok(summary)
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn timestamp(epoch: u64) -> String {
    let remaining = epoch.saturating_sub(
        std::time::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_secs(),
    );
    format!("{epoch} ({}m {}s left)", remaining / 60, remaining % 60)
}

fn card(title: &str, agent: &str, status: &str, data: &Summary) -> String {
    let mut html = format!(
        "<article><small>{}</small><h2>{}</h2><b>{}</b> · {}",
        escape(agent),
        escape(title),
        escape(status),
        escape(&data.activity)
    );
    if let Some(until) = data.until {
        html.push_str(" · retry at ");
        html.push_str(&timestamp(until));
    }
    for (window, reset) in &data.windows {
        let _ = write!(
            html,
            "<p>{} reset {}</p>",
            escape(window),
            timestamp(*reset)
        );
    }
    if data.models.is_empty() {
        html.push_str("<p>Waiting for reported token usage</p>");
    } else {
        html.push_str(
            "<table><tr><th>Model</th><th>Input</th><th>Output</th><th>Cached reads</th></tr>",
        );
        for (model, tokens) in &data.models {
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

/// Gather only containers owned by Agentbox.
///
/// # Errors
///
/// Returns an error when the Docker daemon cannot list jobs.
fn page(name: Option<&str>) -> io::Result<String> {
    let filter = name.map_or_else(
        || "label=agentbox.job".into(),
        |n| format!("label=agentbox.job={n}"),
    );
    let list = Command::new("docker")
        .args([
            "ps",
            "-a",
            "--no-trunc",
            "--filter",
            &filter,
            "--format",
            r#"{{.ID}} {{.Names}} {{.Label "agentbox.job"}}"#,
        ])
        .output()?;
    if !list.status.success() {
        return Err(io::Error::other("cannot list Docker jobs"));
    }
    let mut html = include_str!("dashboard.html").to_owned();
    let mut empty = true;
    for row in String::from_utf8_lossy(&list.stdout).lines() {
        let fields: Vec<_> = row.split_whitespace().collect();
        let [id, container, label] = fields.as_slice() else {
            continue;
        };
        if container != label || !container.starts_with("agentbox-") {
            continue;
        }
        let template = r#"{{json .State}}|{{index .Config.Labels "agentbox.agent"}}|{{index .Config.Labels "agentbox.title"}}"#;
        let info = Command::new("docker")
            .args(["container", "inspect", "--format", template, id])
            .output()?;
        if !info.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&info.stdout);
        let mut parts = text.trim().splitn(3, '|');
        let Ok(state) = serde_json::from_str::<Value>(parts.next().unwrap_or_default()) else {
            continue;
        };
        let agent = parts.next().unwrap_or_default();
        let title = parts.next().filter(|s| !s.is_empty()).unwrap_or(container);
        let status = sandbox::phase(
            state["Status"].as_str().unwrap_or("unknown"),
            &state["ExitCode"].to_string(),
            state["OOMKilled"].as_bool().unwrap_or(false),
        );
        match summary(id) {
            Ok(data) => html.push_str(&card(title, agent, status, &data)),
            Err(_) => html.push_str(&card(
                title,
                agent,
                status,
                &Summary {
                    activity: "logs unavailable".into(),
                    ..Summary::default()
                },
            )),
        }
        empty = false;
    }
    if empty {
        html.push_str("<p>No retained jobs found.</p>");
    }
    html.push_str("</main>");
    Ok(html)
}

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

/// Serve a fixed, read-only dashboard on loopback or print a single snapshot.
///
/// # Errors
///
/// Returns an error if the job path or local listener is unavailable.
pub(super) fn serve(dir: Option<&Path>, once: bool) -> Result<(), Box<dyn Error + Send + Sync>> {
    let name = dir.map(sandbox::job_name).transpose()?;
    if once {
        let snapshot = page(name.as_deref())?
            .replace(r#"<meta http-equiv="refresh" content="15">"#, "")
            .replace("Refreshes every 15 seconds", "Snapshot");
        println!("{snapshot}");
        return Ok(());
    }
    let server = Server::http(ADDRESS)?;
    eprintln!("Agentbox dashboard at http://{ADDRESS}/");
    for request in server.incoming_requests() {
        let response = response(request.method(), request.url(), request.headers(), || {
            page(name.as_deref()).unwrap_or_else(|e| escape(&e.to_string()))
        });
        let _ = request.respond(response);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn response_dashboard_requests() {
        // A browser may send a cross-origin request to a loopback IP.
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
    fn event_provider_totals() {
        // Claude reports both per-model and aggregate totals for the same turn.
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
        let html = card("job", "codex", "done", &data);
        assert!(html.contains("<td>Unspecified</td><td>8</td><td>4</td><td>6</td>"));
    }

    #[test]
    fn card_escaped_activity_and_reset() {
        // Treat every agent-controlled name as text, including malformed events.
        let mut data = Summary::default();
        data.event(&json!({"type":"rate_limit_event","rate_limit_info":{
            "rateLimitType":"weekly","resetsAt":42}}));
        data.event(&json!({"agentbox":"waiting_for_limit","until":162}));
        let html = card("<job>", "A&B", "running", &data);
        assert!(html.contains("&lt;job&gt;"));
        assert!(html.contains("A&amp;B"));
        assert!(html.contains("weekly reset 42"));
        assert!(html.contains("retry at 162"));
        data.event(&json!({"agentbox":"running"}));
        data.event(&json!({"type":"item.started","item":{"type":"<script>"}}));
        let html = card("job", "codex", "running", &data);
        assert!(!html.contains("retry at"));
        assert!(html.contains("&lt;script&gt;"));
        data.event(&json!({"type":"assistant","message":{"content":[{"name":"Read"}]}}));
        assert_eq!(data.activity, "Read");
        data.event(&json!({"type":"result","usage":"invalid"}));
        assert!(data.models.is_empty());
    }
}
