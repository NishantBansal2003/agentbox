//! Serve a local dashboard for retained Gondolin runs.

mod monitor;
mod render;
mod summary;
use super::CommandError;
use crate::runs::{self, RunState, Status};
use clap::Args;
use jiff::tz::TimeZone;
use monitor::VmMonitor;
use render::{
    escape, format_time, page_title, render_header, render_progress, render_settings, render_state,
    render_tiles, render_vm, run_tiles,
};
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use summary::LogSummary;
use tiny_http::{Header, Method, Response, Server};

/// Loopback address the dashboard serves. Requests must name it in their
/// `Host` header, which stops other sites from reading the page through DNS
/// rebinding.
const ADDRESS: &str = "127.0.0.1:8765";
/// Page head before the title. Without scripts, the page reloads every 3
/// seconds. With them, it fetches the page every 3 seconds and swaps in the
/// new body, keeping expanded sections open and their boxes scrolled where
/// they were. It skips a refresh while text is selected, since the swap
/// would clear the selection. When the dashboard cannot be reached, it keeps
/// the last page and says so. The page loads nothing from the network.
const HEAD: &str = "<!doctype html><meta charset=utf-8>\
<meta name=viewport content=\"width=device-width,initial-scale=1\">\
<noscript><meta http-equiv=refresh content=3></noscript><script>\
const key = (d) => (d.closest('section')?.id ?? '') + '/' +\
 (d.dataset.key ?? d.querySelector('summary')?.textContent);\
async function refresh() {\
 try {\
 const response = await fetch('/', { cache: 'no-store' });\
 if (!response.ok) throw new Error(response.statusText);\
 const page = new DOMParser().parseFromString(await response.text(), 'text/html');\
 if (!getSelection().isCollapsed) return;\
 const open = new Set([...document.querySelectorAll('details[open]')].map(key));\
 const scrolled = new Map([...document.querySelectorAll('details[open] .scroll')]\
 .filter((box) => box.scrollTop > 0).map((box) => [key(box.closest('details')), box.scrollTop]));\
 for (const d of page.querySelectorAll('details')) d.open = open.has(key(d));\
 document.title = page.title;\
 document.body.replaceWith(page.body);\
 for (const box of document.querySelectorAll('details[open] .scroll')) {\
 const top = scrolled.get(key(box.closest('details')));\
 if (top) box.scrollTop = top;\
 }\
 } catch {\
 document.body.classList.add('offline');\
 }\
}\
setInterval(refresh, 3000);\
</script>";
/// Page style. Each task is a header card, alert banners, and two columns:
/// the agent's work, and a sidebar of quota and VM meters. Narrow windows
/// stack the columns.
const STYLE: &str = "<style>\
*{box-sizing:border-box}\
body{font:14px/1.45 system-ui,sans-serif;margin:0;color:#1d1d1f;background:#f4f5f7}\
main{max-width:1180px;margin:0 auto;padding:20px 24px}\
h1{font-size:12px;font-weight:600;color:#777;margin:0 0 12px;\
text-transform:uppercase;letter-spacing:.06em}\
h2{font-size:20px;margin:0;overflow-wrap:anywhere}\
h3{font-size:15px;margin:0}\
code,pre{font:12.5px ui-monospace,monospace;overflow-wrap:anywhere}\
pre{background:#f4f5f7;border-radius:6px;padding:8px 10px;margin:6px 0 0;\
white-space:pre-wrap;max-height:320px;overflow:auto}\
.card{background:#fff;border:1px solid #e3e4e8;border-radius:12px;\
padding:16px 18px;margin-bottom:16px}\
.top{display:flex;align-items:center;gap:10px;flex-wrap:wrap}\
.phase{font-size:12px;font-weight:600;border-radius:999px;padding:2px 10px;\
background:#e5e5ea;color:#333}\
.phase.running{background:#e3f6e8;color:#1b7a37}\
.phase.done{background:#e5f0ff;color:#0a5ad4}\
.phase.login-required,.phase.exited{background:#fdecea;color:#b3261e}\
.live{margin-left:auto;color:#555;font-size:13px}\
.live.on::before{content:'';display:inline-block;width:8px;height:8px;\
border-radius:50%;background:#2fb457;box-shadow:0 0 0 3px #d8f3e0;margin-right:7px}\
.state{font-size:15px;margin:12px 0}\
.state b{font-size:16px}\
.tiles{display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));\
gap:10px;margin:12px 0}\
.tile{background:#f7f8fa;border-radius:8px;padding:8px 12px}\
.tile b{display:block;font-size:17px}\
.label,th{font-size:11.5px;font-weight:600;text-transform:uppercase;\
letter-spacing:.04em;color:#777}\
.note,.sub{color:#777;font-size:12.5px}\
.sub{margin:2px 0 10px}\
.dim{color:#666}\
dl{display:grid;grid-template-columns:110px minmax(0,1fr);gap:4px 12px;\
margin:12px 0 0;padding-top:12px;border-top:1px solid #eee;font-size:13px}\
dt{color:#777}\
dd{margin:0;overflow-wrap:anywhere}\
.copy{user-select:all}\
.steps,.problems{border:0;border-radius:8px;padding:10px 12px;margin:0 0 12px}\
.steps{background:#f7f8fa}\
.problems{background:#fdf1f0;display:grid;gap:6px}\
.problems>div{display:grid;grid-template-columns:160px minmax(0,1fr);gap:10px}\
.problems .label,.problems code{color:#b3261e}\
.problems .label{text-transform:none;letter-spacing:0;font-size:13px}\
.chip{font:12px ui-monospace,monospace;background:#eef0ff;color:#3a3fb0;\
border-radius:6px;padding:1px 7px;white-space:nowrap}\
.grid{display:grid;grid-template-columns:minmax(0,1fr) 320px;gap:16px;\
align-items:start}\
@media (max-width:600px){.problems>div{grid-template-columns:minmax(0,1fr);gap:2px}}\
@media (max-width:900px){.grid{grid-template-columns:minmax(0,1fr)}\
.timeline li{grid-template-columns:90px minmax(0,1fr)}}\
details.card>summary{cursor:pointer;list-style:none;display:flex;\
flex-wrap:wrap;align-items:baseline;gap:2px 10px}\
details.card>summary::-webkit-details-marker{display:none}\
details.card>summary::before{content:'▸';color:#999}\
details.card[open]>summary::before{content:'▾'}\
details.card>summary .sub{margin:0 0 0 auto}\
details.card[open]>summary{margin-bottom:8px}\
summary{cursor:pointer}\
table{border-collapse:collapse;width:100%;font-size:13px}\
th{text-align:left;padding:4px 8px;border-bottom:1px solid #eee}\
td{padding:7px 8px;border-top:1px solid #f0f0f2;vertical-align:top;\
overflow-wrap:anywhere}\
tr:first-child td{border-top:0}\
td.fit{width:1%;white-space:nowrap}\
.kind{font-size:11px;font-weight:700;text-transform:uppercase;\
letter-spacing:.04em;border-radius:5px;padding:2px 6px;\
background:#eceff3;color:#4a5563}\
.kind.subagent{background:#efe9ff;color:#6237c8}\
.tool{font-size:11px;font-weight:600;background:#eceff3;border-radius:4px;\
padding:1px 5px;margin-right:6px}\
.name{font-weight:600;margin-right:6px;overflow-wrap:normal}\
.ok{color:#1b7a37;font-weight:600}\
.error{color:#b3261e}\
tr.failed td{background:#fdf1f0}\
tr.old td,tr.old code,tr.old .note{color:#999}\
.timeline{list-style:none;margin:0;padding:0}\
.timeline li{display:grid;grid-template-columns:130px minmax(0,1fr);gap:10px;\
padding:5px 0;border-top:1px solid #f0f0f2}\
.timeline li:first-child{border-top:0}\
.timeline time{color:#777;font-size:12.5px}\
.latest li:last-child{font-weight:600}\
.earlier>summary{color:#2457d6;font-size:13px;margin-bottom:4px}\
.earlier .timeline{max-height:320px;overflow:auto;\
border-bottom:1px dashed #ddd;margin-bottom:4px}\
.meter{margin-bottom:12px}\
.meter:last-child{margin-bottom:0}\
.meter .row{display:flex;justify-content:space-between;font-weight:600}\
.bar{height:7px;border-radius:4px;background:#e8e9ed;margin:5px 0 3px;\
overflow:hidden}\
.bar span{display:block;height:100%;background:#3478f6}\
.bar .warn{background:#f0a020}\
.bar .full{background:#d9362b}\
.bar .plain{background:#8a8f99}\
.alert{background:#fff6e8;border:1px solid #f5b54a;border-radius:10px;\
padding:10px 14px;margin-bottom:16px}\
.alert pre{background:none;padding:0}\
footer{color:#888;font-size:12px;text-align:center}\
#offline{display:none;position:sticky;top:0;background:#fdecea;\
border:1px solid #d93025;border-radius:6px;padding:4px 10px;margin-bottom:12px}\
.offline #offline{display:block}\
</style>";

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
        let page = render(source, zone, &mut summaries);
        let status = if page.is_ok() { 200 } else { 500 };
        let html = page.unwrap_or_else(|err| format!("<p>{}</p>", escape(&err.to_string())));
        let mut response = Response::from_string(html).with_status_code(status);
        if let Ok(header) = Header::from_bytes("Content-Type", "text/html; charset=utf-8") {
            response.add_header(header);
        }
        let _ = request.respond(response);
    }
}

/// Render the page for one task or every registered task. The tab title
/// names a single task's phase, or counts the running tasks.
///
/// # Errors
///
/// Reports an unreadable run registry.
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
    let mut body = String::new();
    let mut phases = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        let cache = caches.entry(task.clone()).or_default();
        phases.push(render_task(&mut body, index, task, cache, now, zone));
    }
    let title = page_title(&tasks, &phases);
    let mut html = format!(
        "{HEAD}<title>{}</title>{STYLE}<main><p id=offline>Cannot reach the dashboard. \
         This page shows its last update.</p><h1>Agentbox</h1>",
        escape(&title)
    );
    if tasks.is_empty() {
        html.push_str(
            "<div class=card><h3>No retained runs</h3><p class=sub>Start one with \
             <code>agentbox start &lt;task folder&gt;</code>, and it shows here.</p></div>",
        );
    }
    html.push_str(&body);
    let _ = write!(
        html,
        "<footer>Page updated {} · times in {}</footer></main>",
        format_time(now, now, zone, true),
        escape(zone.iana_name().unwrap_or("the machine's time zone"))
    );
    Ok(html)
}

/// Append one task's section, with times relative to `now` and shown in
/// `zone`, and return its phase, or `None` when its status cannot be read.
/// `index` gives the section an ID that keeps its expanded parts open across
/// refreshes.
fn render_task(
    html: &mut String,
    index: usize,
    task: &Path,
    cache: &mut TaskCache,
    now: u64,
    zone: &TimeZone,
) -> Option<String> {
    let status = Status::read(task);
    let state = RunState::of_task(task);
    let plan = state.as_ref().ok().and_then(|state| state.plan().ok());
    let log = state
        .and_then(|state| state.open_log())
        .ok()
        .map(fs_err::File::into_file);
    let summary = log
        .and_then(|log| cache.log.update(log).ok())
        .map(|()| &cache.log.summary);
    let _ = write!(html, "<section id=task-{index}><div class=card>");
    let phase = status.as_ref().ok().map(Status::phase);
    render_header(html, task, phase, summary, now);
    let status = match &status {
        Ok(status) => status,
        Err(err) => {
            let _ = write!(
                html,
                "<pre>{}</pre></div></section>",
                escape(&err.to_string())
            );
            return None;
        }
    };
    let running = phase == Some("running");
    let progress = runs::read_progress(&task.join("out")).ok().flatten();
    render_state(html, task, status, summary, now, zone);
    let tiles = run_tiles(summary, progress.as_ref(), running, now, zone);
    render_tiles(html, &tiles);
    if let Some(plan) = &plan {
        render_settings(html, task, plan, summary);
    }
    html.push_str("</div>");
    if let Some(blocker) = status.blocker() {
        let _ = write!(
            html,
            "<div class=alert><b>Blocker</b><pre>{}</pre></div>",
            escape(blocker)
        );
    }
    let mut work = String::new();
    let mut side = String::new();
    if let Some((progress, _)) = &progress {
        render_progress(&mut work, progress, now, zone);
    }
    if let Some(summary) = summary {
        if running {
            summary.render_last_turn_alert(html);
        }
        summary.render_failed_subagents(html, now);
        summary.render_work(&mut work, now, running);
        summary.render_quotas(&mut side, now, zone);
    }
    if running
        && let Some(plan) = &plan
        && let Some(disk) = &plan.disk
    {
        let usage = cache.vm.sample(disk, plan.cpus, now);
        render_vm(&mut side, &usage, plan);
    }
    if side.is_empty() {
        html.push_str(&work);
    } else {
        let _ = write!(
            html,
            "<div class=grid><div>{work}</div><aside>{side}</aside></div>"
        );
    }
    html.push_str("</section>");
    phase.map(str::to_owned)
}

#[cfg(test)]
mod tests;
