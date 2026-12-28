//! Serve a local dashboard for retained Gondolin runs.

mod format;
mod monitor;
mod page;
mod summary;
use super::CommandError;
use crate::runs::{self, Status};
use askama::Template;
use clap::Args;
use format::Clock;
use jiff::tz::TimeZone;
use monitor::VmMonitor;
use page::{Page, Task};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use summary::LogSummary;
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

/// Display one task or all retained tasks in the host registry.
enum Source {
    Task(PathBuf),
    Registry(PathBuf),
}

/// The dashboard could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum DashboardError {
    /// Underlying listener startup error, rendered as text by the HTTP server.
    #[error("cannot serve dashboard at {ADDRESS}: {0}")]
    Listen(String),
    /// The dashboard template could not be rendered.
    #[error("cannot render dashboard: {0}")]
    Render(#[source] askama::Error),
}

/// Dashboard state kept for one task between refreshes.
#[derive(Default)]
struct TaskCache {
    /// Summary of the task's log.
    log: LogSummary,
    /// Samples of the task's VM process.
    vm: VmMonitor,
}

impl DashboardArgs {
    /// Serve retained VM status on host loopback.
    ///
    /// # Errors
    /// Reports an unavailable task, registry location or listener.
    pub fn execute(self) -> Result<(), CommandError> {
        let source = self.source()?;
        let server =
            Server::http(ADDRESS).map_err(|err| DashboardError::Listen(err.to_string()))?;
        let zone = TimeZone::try_system().unwrap_or(TimeZone::UTC);
        serve(&server, &source, &zone);
        Ok(())
    }

    /// Select a readable task or locate the registry before binding.
    fn source(self) -> Result<Source, CommandError> {
        if let Some(task) = self.task_dir {
            let task = crate::vm::resolve(&task, "task", true)?;
            Status::read(&task)?;
            Ok(Source::Task(task))
        } else {
            Ok(Source::Registry(runs::registry()?))
        }
    }
}

/// Respond to requests addressed to this listener until it closes.
fn serve(server: &Server, source: &Source, zone: &TimeZone) {
    let address = server.server_addr().to_string();
    // Keep each task's summary between refreshes and read only new lines.
    let mut summaries = HashMap::new();
    for request in server.incoming_requests() {
        let same_host = request
            .headers()
            .iter()
            .any(|header| header.field.equiv("Host") && header.value.as_str() == address);
        if !same_host || request.method() != &Method::Get || request.url() != "/" {
            let _ = request.respond(Response::empty(404));
            continue;
        }
        let response = match render(source, zone, &mut summaries) {
            Ok(html) => {
                let mut response = Response::from_string(html);
                if let Ok(header) = Header::from_bytes("Content-Type", "text/html; charset=utf-8") {
                    response.add_header(header);
                }
                response
            }
            Err(err) => Response::from_string(err.to_string()).with_status_code(500),
        };
        let _ = request.respond(response);
    }
}

/// Render the page for one task or every registered task. The tab title
/// names a single task's phase, or counts the running tasks.
///
/// # Errors
///
/// Reports registry and template errors.
fn render(
    source: &Source,
    zone: &TimeZone,
    caches: &mut HashMap<PathBuf, TaskCache>,
) -> Result<String, CommandError> {
    let tasks = match source {
        Source::Task(task) => vec![task.clone()],
        Source::Registry(directory) => runs::registered_tasks(directory)?,
    };
    // A clock before 1970 shows every reset as due.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let clock = Clock {
        now,
        zone: zone.clone(),
    };
    let sections = tasks
        .into_iter()
        .map(|task| {
            let cache = caches.entry(task.clone()).or_default();
            Task::read(&task, cache, &clock)
        })
        .collect();
    Ok(Page::new(sections, &clock)
        .render()
        .map_err(DashboardError::Render)?)
}

#[cfg(test)]
mod tests;
