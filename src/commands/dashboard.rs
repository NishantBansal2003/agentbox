//! Serve a local dashboard for retained Gondolin runs.

use super::CommandError;
use crate::runner::LogEvent;
use crate::runs::{self, RunState, Status};
use crate::vm::Request;
use clap::Args;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tiny_http::{Header, Method, Response, Server};

/// Loopback address the dashboard serves. Requests must name it in their
/// `Host` header, which stops other sites from reading the page through DNS
/// rebinding.
const ADDRESS: &str = "127.0.0.1:8765";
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
const LINE_CHARS: usize = 120;
/// Longest subagent name shown beside the subagent's tool calls.
const AGENT_CHARS: usize = 40;
/// Number of finished subagents and background commands kept and shown.
const FINISHED_TASKS: usize = 5;
/// Number of the last PROGRESS.md lines shown before earlier lines expand.
const PROGRESS_SHOWN: usize = 3;
/// Age in seconds after which a tool call or error is shown greyed out.
const STALE_SECONDS: u64 = 600;
/// Used fraction of a quota or disk image at which its bar turns amber.
const WARN_USE: f64 = 0.75;
/// Used fraction at which a bar turns red.
const FULL_USE: f64 = 0.9;
/// Longest span of disk image sizes kept to show the image's growth, in
/// seconds.
const DISK_TREND_SECONDS: u64 = 3600;
/// Shortest interval between kept disk image sizes, in seconds. Growth is
/// shown once the kept sizes span at least this long.
const DISK_SAMPLE_SECONDS: u64 = 60;
/// Bytes kept from the end of the log's read part. When they change, the
/// log was started again, even if it has since grown past the old size.
const LOG_CHECK_BYTES: usize = 64;
/// Bytes in one GiB, for memory and disk sizes.
const GIB: f64 = 1_073_741_824.0;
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
    /// Model of the lead agent's latest message, else of its session.
    lead_model: Option<String>,
    /// Model of each subagent's latest message, by the ID of the lead's
    /// call that started the subagent.
    subagent_models: HashMap<String, String>,
    /// Latest supervisor phase, provider event or tool name. The page
    /// describes it in words.
    activity: String,
    /// Next turn's start reported by the supervisor, in Unix seconds.
    retry_at: Option<u64>,
    /// Latest usage reported for each provider quota window, by name.
    quotas: BTreeMap<String, Quota>,
    /// The last tool calls, oldest first, at most [`TOOL_HISTORY`].
    recent_tools: VecDeque<ToolCall>,
    /// Number of the supervisor's current turn.
    turn: Option<u16>,
    /// Turns the supervisor may run before it stops, when it reports them.
    turn_limit: Option<u16>,
    /// Error of the latest turn when it failed, kept by [`keep_error`].
    turn_error: Option<String>,
    /// Latest plain-text line since the turn started, such as a sandbox
    /// failure, kept by [`keep_error`].
    sandbox_message: Option<String>,
    /// Time of the log's first timed event, in Unix seconds. A run's log
    /// starts with the run and grows across resumes.
    run_started: Option<u64>,
    /// Time the current provider session started, in Unix seconds.
    turn_started: Option<u64>,
    /// Time the log last changed, in Unix seconds.
    last_output: Option<u64>,
    /// Running subagents and background commands, and the last
    /// [`FINISHED_TASKS`] finished ones, in start order.
    tasks: Vec<BackgroundTask>,
    /// Names of the subagents the lead agent started, cut to
    /// [`AGENT_CHARS`], by the ID of the call that started them. A resumed
    /// subagent's events still name that call.
    subagents: HashMap<String, String>,
    /// ID of the lead's call that first started each subagent, by task ID.
    /// A subagent resumed by a later call keeps its task ID, and its events
    /// still name the first call.
    subagent_calls: HashMap<String, String>,
}

/// Latest report for one provider quota window.
#[derive(Default)]
struct Quota {
    /// Fraction of the window used, where 1 is the whole quota.
    used: Option<f64>,
    /// Reset time in Unix seconds.
    reset: Option<u64>,
}

/// One tool call shown under recent tool calls or recent errors.
#[derive(Clone)]
struct ToolCall {
    /// Who made the call: `lead`, or the subagent's name.
    agent: String,
    /// Tool name, such as `Bash` or `Agent`.
    tool: String,
    /// Provider ID that the call's result refers to.
    id: Option<String>,
    /// What the call runs or works on, cut to [`COMMAND_CHARS`].
    command: Option<String>,
    /// Time of the call, or of the failure in recent errors, in Unix seconds.
    at: Option<u64>,
    /// Output of a failed call, kept by [`keep_error`].
    error: Option<String>,
}

/// A subagent or background command that Claude reported starting.
struct BackgroundTask {
    /// Claude's ID for the task, which its later events repeat.
    id: String,
    /// Whether the task is a subagent rather than a background command.
    subagent: bool,
    /// ID of the lead's call that first started a subagent, which the
    /// subagent's events name as their parent.
    call: Option<String>,
    /// The subagent's description or the command, cut to [`COMMAND_CHARS`].
    description: Option<String>,
    /// What a running subagent does now, cut to [`LINE_CHARS`].
    progress: Option<String>,
    /// Start time in Unix seconds.
    started: Option<u64>,
    /// End time in Unix seconds.
    ended: Option<u64>,
    /// Whether Claude reported the task finished.
    finished: bool,
    /// Final state Claude reported, such as `completed`.
    status: Option<String>,
    /// Claude's explanation of a failed task, kept by [`keep_error`].
    failure: Option<String>,
}

/// Dashboard state kept for one task between refreshes.
#[derive(Default)]
struct TaskCache {
    /// Summary of the task's log.
    log: LogSummary,
    /// Samples of the task's VM process.
    vm: VmMonitor,
}

/// A run summary and the log offset it has read up to.
#[derive(Default)]
struct LogSummary {
    /// Byte offset just past the last complete line already summarized.
    offset: u64,
    /// The last [`LOG_CHECK_BYTES`] bytes before `offset`, or fewer.
    tail: Vec<u8>,
    /// Totals and activity from the lines before `offset`.
    summary: RunSummary,
}

/// Finds a task's QEMU process and samples its resource use on the host.
#[derive(Default)]
struct VmMonitor {
    /// QEMU process found for the task's disk, kept while it runs.
    pid: Option<u32>,
    /// CPU time in clock ticks at the previous sample, and when it was taken.
    last_cpu: Option<(u64, Instant)>,
    /// CPU use between the last two samples, as a fraction of all vCPUs.
    cpu: Option<f64>,
    /// Disk image sizes in bytes and when they were measured, in Unix
    /// seconds, oldest first. They span at most [`DISK_TREND_SECONDS`].
    disk_history: VecDeque<(u64, u64)>,
}

/// A task VM's resource use as seen from the host.
#[derive(Default)]
struct VmUse {
    /// CPU use as a fraction of the VM's vCPUs.
    cpu: Option<f64>,
    /// Resident memory of the QEMU process in bytes. It includes the guest's
    /// page cache, so it rises to the VM's limit and stays there.
    memory: Option<u64>,
    /// Bytes allocated to the disk image. Space the guest frees stays
    /// allocated, so this never shrinks.
    disk: Option<u64>,
    /// Bytes the disk image grew by, and the seconds it grew over.
    disk_growth: Option<(u64, u64)>,
}

/// A headline figure in a task's header: what it is, its value and a note
/// under it.
struct Tile {
    /// What the figure is.
    label: &'static str,
    /// The figure.
    value: String,
    /// When it happened, or what it means.
    note: String,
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

/// Render the page for one task or every registered task. The tab title
/// names a single task's phase, or counts the running tasks.
///
/// # Errors
///
/// Reports an unreadable run registry.
fn render(
    task: Option<&PathBuf>,
    caches: &mut HashMap<PathBuf, TaskCache>,
) -> Result<String, CommandError> {
    let tasks = task.map_or_else(runs::registered_tasks, |task| Ok(vec![task.clone()]))?;
    // A clock before 1970 shows every reset as due.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    // Times show in the time zone of the machine that serves the page, or
    // in UTC when it cannot be read.
    let zone = TimeZone::try_system().unwrap_or(TimeZone::UTC);
    let mut body = String::new();
    let mut phases = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        let cache = caches.entry(task.clone()).or_default();
        phases.push(render_task(&mut body, index, task, cache, now, &zone));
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
        format_time(now, now, &zone, true),
        escape(zone.iana_name().unwrap_or("the machine's time zone"))
    );
    Ok(html)
}

/// Title the page after a single task and its phase, or count the running
/// tasks among `phases`, which holds each task's phase in order.
fn page_title(tasks: &[PathBuf], phases: &[Option<String>]) -> String {
    match (tasks, phases) {
        ([], _) => "Agentbox".to_owned(),
        ([task], [Some(phase)]) => format!("{} · {}", task_name(task), phase_label(phase)),
        _ => {
            let running = phases
                .iter()
                .filter(|phase| phase.as_deref() == Some("running"))
                .count();
            format!("Agentbox · {running} running")
        }
    }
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
    let log = state.and_then(|state| state.open_log()).ok();
    let summary = log
        .and_then(|log| cache.log.update(log).ok())
        .map(|()| &cache.log.summary);
    let _ = write!(html, "<section id=task-{index}><div class=card>");
    let phase = status.as_ref().ok().map(Status::phase);
    render_header(html, task, phase, summary, now);
    let status = match status {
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
    let running = status.phase() == "running";
    let progress = plan
        .as_ref()
        .and_then(|plan| runs::read_progress(plan.output.as_deref()).ok().flatten());
    render_state(html, task, &status, plan.as_ref(), summary, now, zone);
    let tiles = run_tiles(summary, progress.as_ref(), running, now, zone);
    render_tiles(html, &tiles);
    render_settings(html, task, plan.as_ref(), summary);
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
    let usage = plan
        .as_ref()
        .and_then(|plan| Some((plan.disk.as_deref().filter(|_| running)?, plan.cpus)))
        .map(|(disk, cpus)| cache.vm.sample(disk, cpus, now));
    if let (Some(usage), Some(plan)) = (&usage, &plan) {
        render_vm(&mut side, usage, plan);
    }
    render_columns(html, &work, &side);
    html.push_str("</section>");
    Some(status.phase().to_owned())
}

/// Append the agent's `work` beside a sidebar of `side` meters, or `work`
/// alone when the sidebar is empty.
fn render_columns(html: &mut String, work: &str, side: &str) {
    if side.is_empty() {
        html.push_str(work);
        return;
    }
    let _ = write!(
        html,
        "<div class=grid><div>{work}</div><aside>{side}</aside></div>"
    );
}

impl LogSummary {
    /// Summarize the complete lines added since the last update. A log that
    /// is shorter, or whose bytes before the offset changed, was started
    /// again, so the summary starts again.
    ///
    /// # Errors
    ///
    /// Reports a log that cannot be read.
    fn update(&mut self, mut log: File) -> io::Result<()> {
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

impl RunSummary {
    /// Fold a supervisor update or provider event into the run summary.
    fn record_event(&mut self, log_event: &LogEvent) {
        if let Some(phase) = log_event.supervisor_phase() {
            phase.clone_into(&mut self.activity);
            self.retry_at = log_event.until;
            if phase == "running" {
                self.turn = log_event.turn;
                self.turn_limit = log_event.turns;
                self.turn_error = None;
                self.sandbox_message = None;
            }
            return;
        }
        if !log_event.is_provider_event() {
            return;
        }
        if self.run_started.is_none() {
            self.run_started = log_event.written_at();
        }
        match log_event.event_type.as_deref() {
            Some("rate_limit_event") => self.record_quotas(log_event),
            Some("result" | "turn.completed") => {
                self.turn_error = log_event.turn_error().as_deref().map(keep_error);
                self.activity = "turn ended".into();
            }
            Some("error" | "turn.failed") => {
                self.turn_error = log_event.turn_error().as_deref().map(keep_error);
            }
            Some("system" | "thread.started") if log_event.is_session_start() => {
                if let Some(model) = &log_event.model {
                    self.lead_model = Some(model.clone());
                }
                self.activity = "session started".into();
                self.turn_started = log_event.written_at();
            }
            Some("system") => self.record_task(log_event),
            Some("item.started" | "item.completed") => {
                let item = log_event.item_type().unwrap_or("working");
                self.activity = item.into();
                // A completed item repeats the call its start already listed.
                if log_event.event_type.as_deref() == Some("item.started") {
                    self.record_tool_call(ToolCall {
                        agent: "lead".into(),
                        tool: item.to_owned(),
                        id: None,
                        command: None,
                        at: None,
                        error: None,
                    });
                }
            }
            Some("assistant") => {
                self.record_model(log_event);
                let Some(tool) = log_event.assistant_tool() else {
                    self.activity = "responding".into();
                    return;
                };
                self.activity = tool.into();
                let started =
                    log_event.parent_tool_use_id().is_none() && matches!(tool, "Agent" | "Task");
                if started
                    && let (Some(id), Some(name)) = (
                        log_event.assistant_tool_id(),
                        log_event.assistant_tool_command(),
                    )
                {
                    self.subagents.insert(id.to_owned(), cut(name, AGENT_CHARS));
                }
                self.record_tool_call(ToolCall {
                    agent: self.agent_name(log_event.parent_tool_use_id()),
                    tool: tool.to_owned(),
                    id: log_event.assistant_tool_id().map(str::to_owned),
                    command: log_event
                        .assistant_tool_command()
                        .map(|text| cut(text, COMMAND_CHARS)),
                    at: log_event.written_at(),
                    error: None,
                });
            }
            Some("user") => {
                for (id, output) in log_event.tool_errors() {
                    self.record_tool_error(id, &output);
                }
            }
            _ => {}
        }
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
    fn record_quotas(&mut self, log_event: &LogEvent) {
        let Some(rate_limit) = &log_event.rate_limit_info else {
            return;
        };
        for (window, used, reset) in rate_limit.windows() {
            let quota = self.quotas.entry(window.to_owned()).or_default();
            quota.used = used.or(quota.used);
            quota.reset = reset.or(quota.reset);
        }
    }

    /// Track a subagent or background command that Claude starts, reports
    /// on or finishes, keeping at most [`FINISHED_TASKS`] finished ones.
    /// Other tasks, such as foreground commands, are ignored.
    fn record_task(&mut self, log_event: &LogEvent) {
        if let Some((id, kind, description)) = log_event.task_started() {
            let subagent = match kind {
                "local_agent" => true,
                "local_bash" => false,
                _ => return,
            };
            let call = log_event.task_tool_use_id().map(|call| {
                self.subagent_calls
                    .entry(id.to_owned())
                    .or_insert_with(|| call.to_owned())
                    .clone()
            });
            self.tasks.push(BackgroundTask {
                id: id.to_owned(),
                subagent,
                call,
                description: description.map(|text| cut(text, COMMAND_CHARS)),
                progress: None,
                started: log_event.written_at(),
                ended: None,
                finished: false,
                status: None,
                failure: None,
            });
            return;
        }
        if let Some((id, progress)) = log_event.task_progress() {
            if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                task.progress = progress.map(|text| cut(text, LINE_CHARS));
            }
            return;
        }
        let Some((id, status, summary)) = log_event.task_finished() else {
            return;
        };
        let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) else {
            return;
        };
        task.finished = true;
        task.ended = log_event.written_at();
        task.status = status.map(str::to_owned);
        task.failure = summary.filter(|_| status == Some("failed")).map(keep_error);
        let finished = self.tasks.iter().filter(|task| task.finished).count();
        let mut extra = finished.saturating_sub(FINISHED_TASKS);
        self.tasks.retain(|task| {
            let drop = task.finished && extra > 0;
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
            .cloned()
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

    /// Record the model that wrote an assistant message, as the lead's or as
    /// that of the subagent the parent call started.
    fn record_model(&mut self, log_event: &LogEvent) {
        let Some(model) = log_event.assistant_model() else {
            return;
        };
        let Some(parent) = log_event.parent_tool_use_id() else {
            self.lead_model = Some(model.to_owned());
            return;
        };
        self.subagent_models
            .insert(parent.to_owned(), model.to_owned());
    }

    /// Return the model of a subagent's latest message.
    fn task_model(&self, task: &BackgroundTask) -> Option<&str> {
        let model = self.subagent_models.get(task.call.as_deref()?)?;
        Some(model.as_str())
    }

    /// Append what a running task does now in words. While the supervisor
    /// waits, add when the next turn starts, relative to `now` and in `zone`,
    /// and for a usage limit, the fullest quota window. Before a retry, add
    /// why the last turn failed.
    fn render_activity(&self, html: &mut String, now: u64, zone: &TimeZone) {
        let _ = write!(
            html,
            "<p class=state><b>{}</b>",
            escape(&describe_activity(&self.activity))
        );
        if let Some(time) = self.retry_at {
            let _ = write!(
                html,
                " · next turn at {} ({})",
                format_time(time, now, zone, false),
                format_wait(time, now)
            );
        }
        let fullest = self
            .quotas
            .iter()
            .filter(|(_, quota)| !quota.has_reset(now))
            .filter_map(|(window, quota)| Some((window, quota.used?)))
            .max_by(|left, right| left.1.total_cmp(&right.1));
        if self.activity == "waiting_for_limit"
            && let Some((window, used)) = fullest
        {
            let _ = write!(
                html,
                " · {} {:.0}% used",
                escape(&quota_name(window)),
                percent(used)
            );
        }
        html.push_str("</p>");
        if self.activity == "retry"
            && let Some(error) = &self.turn_error
        {
            render_problems(
                html,
                &[("Last turn failed", error_headline(error), error.as_str())],
            );
        }
    }

    /// Append an alert while the supervisor runs its last allowed turn.
    fn render_last_turn_alert(&self, html: &mut String) {
        let (Some(turn), Some(limit)) = (self.turn, self.turn_limit) else {
            return;
        };
        if turn < limit {
            return;
        }
        html.push_str(
            "<div class=alert><b>This is the last allowed turn.</b> If it fails or ends \
             without finishing, the run stops until it is resumed.</div>",
        );
    }

    /// Append an alert listing the subagents that failed in the current
    /// provider session, with when they ended relative to `now` and why.
    fn render_failed_subagents(&self, html: &mut String, now: u64) {
        let failed: Vec<_> = self
            .tasks
            .iter()
            .filter(|task| task.subagent && task.failure.is_some())
            .filter(|task| {
                task.ended
                    .zip(self.turn_started)
                    .is_none_or(|(ended, started)| ended >= started)
            })
            .collect();
        if failed.is_empty() {
            return;
        }
        html.push_str("<div class=alert><b>Subagents that failed in this session</b>");
        for task in failed {
            let name = task.description.as_deref().unwrap_or("subagent");
            let ended = task.ended.map_or_else(String::new, |time| {
                format!(" · ended {}", format_age(time, now))
            });
            let _ = write!(html, "<div>{}{ended}</div><div class=error>", escape(name));
            if let Some(failure) = &task.failure {
                render_text(html, &error_headline(failure), failure, None);
            }
            html.push_str("</div>");
        }
        html.push_str("</div>");
    }

    /// Append the subagents and background commands still running, or cut
    /// off when the run is not `running`, then, collapsed, the ones that
    /// finished and the recent tool calls, with times relative to `now`.
    fn render_work(&self, html: &mut String, now: u64, running: bool) {
        let (finished, unfinished): (Vec<_>, Vec<_>) =
            self.tasks.iter().partition(|task| task.finished);
        if !unfinished.is_empty() {
            let (heading, about) = if running {
                (
                    "Working now",
                    "Subagents and background commands still running",
                )
            } else {
                (
                    "Left unfinished",
                    "Subagents and background commands that were running when the run stopped",
                )
            };
            let _ = write!(
                html,
                "<div class=card><h3>{heading}</h3><p class=sub>{about} · {}</p><table>",
                unfinished.len()
            );
            for task in unfinished {
                render_running_task(html, task, self.task_model(task), now, running);
            }
            html.push_str("</table></div>");
        }
        if !finished.is_empty() {
            let failed = finished
                .iter()
                .filter(|task| task.status.as_deref() == Some("failed"))
                .count();
            let failed = match failed {
                0 => "none failed".to_owned(),
                count => format!("{count} failed"),
            };
            let _ = write!(
                html,
                "<details class=card data-key=finished><summary><h3>Finished work</h3>\
                 <span class=sub>Subagents and background commands that ended, newest \
                 first · {failed}</span></summary><table><tr><th></th><th>What</th>\
                 <th>Result</th><th>Ran</th><th>Ended</th></tr>"
            );
            for task in finished.iter().rev() {
                render_finished_task(html, task, self.task_model(task), now);
            }
            html.push_str("</table></details>");
        }
        if let Some(latest) = self.recent_tools.back() {
            let _ = write!(
                html,
                "<details class=card data-key=tools><summary><h3>Recent actions</h3>\
                 <span class=sub>Tool calls by the lead and subagents, newest first{}\
                 </span></summary><table><tr><th>When</th><th>Who</th><th>What it ran</th>\
                 </tr>",
                latest_age(latest, now)
            );
            for (call, count) in self.tool_rows() {
                render_tool_call(html, call, count, now);
            }
            html.push_str("</table></details>");
        }
    }

    /// Append a meter for each quota window, with its reset relative to
    /// `now` and in `zone`. A window past its reset has no current usage
    /// until the provider reports again.
    fn render_quotas(&self, html: &mut String, now: u64, zone: &TimeZone) {
        if self.quotas.is_empty() {
            return;
        }
        html.push_str(
            "<div class=card><h3>Usage limits</h3><p class=sub>How much of the agent's plan \
             quota is used</p>",
        );
        for (window, quota) in &self.quotas {
            let name = quota_name(window);
            let reset = quota.reset.map(|reset| {
                (
                    format_time(reset, now, zone, false),
                    format_wait(reset, now),
                )
            });
            if quota.has_reset(now) {
                let note = reset.map_or_else(String::new, |(time, _)| {
                    format!("reset at {time} · waiting for a new report")
                });
                render_meter(html, &name, None, "", &note);
                continue;
            }
            let note = reset.map_or_else(String::new, |(time, wait)| {
                format!("resets {time} · {wait}")
            });
            render_meter(html, &name, quota.used, level(quota.used), &note);
        }
        html.push_str("</div>");
    }

    /// Return the newest tool calls, newest first, at most [`RECENT_TOOLS`]
    /// rows. Consecutive identical calls share a row with their count.
    fn tool_rows(&self) -> Vec<(&ToolCall, usize)> {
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
    fn has_reset(&self, now: u64) -> bool {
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

impl VmMonitor {
    /// Sample the QEMU process that runs `disk` at `now`, in Unix seconds,
    /// finding it again when the VM has restarted. CPU use needs two
    /// samples, so the first has none. `cpus` is the VM's vCPU count, or one
    /// core when unknown.
    fn sample(&mut self, disk: &Path, cpus: Option<u16>, now: u64) -> VmUse {
        let disk_bytes = fs::metadata(disk)
            .ok()
            .map(|metadata| metadata.blocks().saturating_mul(512));
        let disk_growth = disk_bytes.and_then(|bytes| self.record_disk(bytes, now));
        self.pid = self
            .pid
            .filter(|pid| runs_disk(*pid, disk))
            .or_else(|| find_vm_process(disk));
        let Some(pid) = self.pid else {
            self.last_cpu = None;
            self.cpu = None;
            return VmUse {
                disk: disk_bytes,
                disk_growth,
                ..VmUse::default()
            };
        };
        let ticks = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| cpu_ticks(&stat));
        if let Some(ticks) = ticks {
            let sampled = Instant::now();
            if let Some((previous, at)) = self.last_cpu {
                self.cpu = cpu_fraction(
                    ticks.saturating_sub(previous),
                    sampled.duration_since(at),
                    rustix::param::clock_ticks_per_second(),
                    cpus.unwrap_or(1),
                );
            }
            self.last_cpu = Some((ticks, sampled));
        }
        VmUse {
            cpu: self.cpu,
            memory: fs::read_to_string(format!("/proc/{pid}/status"))
                .ok()
                .and_then(|status| resident_bytes(&status)),
            disk: disk_bytes,
            disk_growth,
        }
    }

    /// Keep the disk image's size `bytes` at `now` when the last kept size
    /// is at least [`DISK_SAMPLE_SECONDS`] old, and forget sizes older than
    /// [`DISK_TREND_SECONDS`]. Return how much the image grew since the
    /// oldest kept size and over how many seconds, once they span at least
    /// [`DISK_SAMPLE_SECONDS`].
    fn record_disk(&mut self, bytes: u64, now: u64) -> Option<(u64, u64)> {
        let due = self
            .disk_history
            .back()
            .is_none_or(|(time, _)| now.saturating_sub(*time) >= DISK_SAMPLE_SECONDS);
        if due {
            self.disk_history.push_back((now, bytes));
        }
        while self
            .disk_history
            .front()
            .is_some_and(|(time, _)| now.saturating_sub(*time) > DISK_TREND_SECONDS)
        {
            self.disk_history.pop_front();
        }
        let (time, oldest) = *self.disk_history.front()?;
        let span = now.saturating_sub(time);
        (span >= DISK_SAMPLE_SECONDS).then(|| (bytes.saturating_sub(oldest), span))
    }
}

/// Find the QEMU process that runs `disk`. Gondolin passes each VM's disk
/// to QEMU as a `file=` drive option, and every task has its own disk.
fn find_vm_process(disk: &Path) -> Option<u32> {
    fs::read_dir("/proc")
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .find(|pid| runs_disk(*pid, disk))
}

/// Check whether process `pid` is a VM whose command line names `disk`.
fn runs_disk(pid: u32, disk: &Path) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| cmdline_uses_disk(&cmdline, disk))
}

/// Check whether a NUL-separated command line passes `disk` as a drive file.
fn cmdline_uses_disk(cmdline: &[u8], disk: &Path) -> bool {
    let file = format!("file={}", disk.display());
    cmdline.split(|byte| *byte == 0).any(|argument| {
        argument
            .strip_prefix(file.as_bytes())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b","))
    })
}

/// Read a process's user and system CPU time, in clock ticks, from its
/// `/proc/<pid>/stat` line. The name field can hold spaces and brackets, so
/// fields are counted from its closing bracket.
fn cpu_ticks(stat: &str) -> Option<u64> {
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    user.checked_add(system)
}

/// Read a process's resident memory in bytes from its `/proc/<pid>/status`.
fn resident_bytes(status: &str) -> Option<u64> {
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// Return CPU time used over `elapsed` as a fraction of `cpus` cores.
fn cpu_fraction(ticks: u64, elapsed: Duration, ticks_per_second: u64, cpus: u16) -> Option<f64> {
    let ticks = f64::from(u32::try_from(ticks).ok()?);
    let ticks_per_second = f64::from(u32::try_from(ticks_per_second).ok()?);
    let capacity = elapsed.as_secs_f64() * ticks_per_second * f64::from(cpus);
    (capacity > 0.0).then_some(ticks / capacity)
}

/// Append the task's name and phase, and when the agent last wrote output,
/// relative to `now`, marked live while the task runs.
fn render_header(
    html: &mut String,
    task: &Path,
    phase: Option<&str>,
    summary: Option<&RunSummary>,
    now: u64,
) {
    let _ = write!(html, "<div class=top><h2>{}</h2>", escape(&task_name(task)));
    if let Some(phase) = phase {
        let _ = write!(
            html,
            "<span class=\"phase {}\">{}</span>",
            escape(phase),
            phase_label(phase)
        );
    }
    if let Some(time) = summary.and_then(|summary| summary.last_output) {
        let live = if phase == Some("running") { " on" } else { "" };
        let _ = write!(
            html,
            "<span class=\"live{live}\">Last output {}</span>",
            format_age(time, now)
        );
    }
    html.push_str("</div>");
}

/// Return the run's headline figures: when it started, its turn, how long
/// the current provider session has run, and when PROGRESS.md last changed,
/// relative to `now` and in `zone`. The session shows only while a
/// `running` task is not waiting. A session restarts within a turn after a
/// usage limit wait.
fn run_tiles(
    summary: Option<&RunSummary>,
    progress: Option<&(String, Option<u64>)>,
    running: bool,
    now: u64,
    zone: &TimeZone,
) -> Vec<Tile> {
    let mut tiles = Vec::new();
    if let Some(summary) = summary {
        if let Some(time) = summary.run_started {
            tiles.push(Tile {
                label: "Run started",
                value: format_age(time, now),
                note: format_time(time, now, zone, false),
            });
        }
        if let Some(turn) = summary.turn {
            tiles.push(turn_tile(turn, summary.turn_limit));
        }
        if let Some(time) = summary.turn_started
            && running
            && summary.retry_at.is_none()
        {
            tiles.push(Tile {
                label: "Current session",
                value: format_duration(now.saturating_sub(time)),
                note: format!("started {}", format_time(time, now, zone, false)),
            });
        }
    }
    if let Some((_, Some(time))) = progress {
        tiles.push(Tile {
            label: "Progress updated",
            value: format_age(*time, now),
            note: format_time(*time, now, zone, false),
        });
    }
    tiles
}

/// Describe the supervisor's `turn` and how many more its `limit` allows.
fn turn_tile(turn: u16, limit: Option<u16>) -> Tile {
    let Some(limit) = limit else {
        return Tile {
            label: "Turn",
            value: turn.to_string(),
            note: String::new(),
        };
    };
    let note = match limit.saturating_sub(turn) {
        0 => "the last allowed turn".to_owned(),
        left => format!("{left} more allowed"),
    };
    Tile {
        label: "Turn",
        value: format!("{turn} of {limit}"),
        note,
    }
}

/// Append the headline figures as a row of tiles.
fn render_tiles(html: &mut String, tiles: &[Tile]) {
    if tiles.is_empty() {
        return;
    }
    html.push_str("<div class=tiles>");
    for tile in tiles {
        let _ = write!(
            html,
            "<div class=tile><span class=label>{}</span><b>{}</b><span class=note>{}</span></div>",
            tile.label,
            escape(&tile.value),
            escape(&tile.note)
        );
    }
    html.push_str("</div>");
}

/// Append the task's folder to copy and, from its plan, the project it
/// works on, the models its lead and subagents use, and its effort.
fn render_settings(
    html: &mut String,
    task: &Path,
    plan: Option<&Request>,
    summary: Option<&RunSummary>,
) {
    let _ = write!(
        html,
        "<dl><dt>Task folder</dt><dd><code class=copy>{}</code></dd>",
        escape(&task.to_string_lossy())
    );
    if let Some(plan) = plan {
        match (&plan.checkout, &plan.source) {
            (Some(checkout), _) => {
                let _ = write!(
                    html,
                    "<dt>Project</dt><dd><code>{}</code></dd>",
                    escape(&checkout.to_string_lossy())
                );
            }
            (None, Some(source)) => {
                let _ = write!(
                    html,
                    "<dt>Project</dt><dd>copied from <code>{}</code></dd>",
                    escape(&source.to_string_lossy())
                );
            }
            (None, None) => {}
        }
    }
    let background = plan.and_then(|plan| plan.background.as_ref());
    render_models(
        html,
        background.and_then(|background| background.model.as_deref()),
        summary,
    );
    if let Some(effort) = background.and_then(|background| background.effort.as_ref()) {
        let _ = write!(html, "<dt>Effort</dt><dd>{}</dd>", escape(effort));
    }
    html.push_str("</dl>");
}

/// Append the models the lead and subagents use. The log names the model
/// in use. The `configured` name, which may be an alias, stands in for the
/// lead's until the agent's first message.
fn render_models(html: &mut String, configured: Option<&str>, summary: Option<&RunSummary>) {
    let lead = summary
        .and_then(|summary| summary.lead_model.as_deref())
        .or(configured)
        .filter(|model| !model.is_empty());
    let subagents: BTreeSet<_> = summary
        .into_iter()
        .flat_map(|summary| summary.subagent_models.values())
        .collect();
    let mut parts = Vec::new();
    if let Some(lead) = lead {
        parts.push(format!("lead <span class=chip>{}</span>", escape(lead)));
    }
    if !subagents.is_empty() {
        let chips: Vec<_> = subagents
            .iter()
            .map(|model| format!("<span class=chip>{}</span>", escape(model)))
            .collect();
        parts.push(format!("subagents {}", chips.join(" ")));
    }
    if !parts.is_empty() {
        let _ = write!(html, "<dt>Models</dt><dd>{}</dd>", parts.join(" · "));
    }
}

/// Append what a running task does, with times relative to `now` and in
/// `zone`, or how a task ended and the commands that continue it. An exited
/// task also shows why its last turn failed and the sandbox's last
/// plain-text message.
fn render_state(
    html: &mut String,
    task: &Path,
    status: &Status,
    plan: Option<&Request>,
    summary: Option<&RunSummary>,
    now: u64,
    zone: &TimeZone,
) {
    let path = task.to_string_lossy();
    let resume = ("Continue", format!("agentbox resume {path}"));
    let (headline, steps, exited) = match (status.phase(), status.exit_code()) {
        ("running", _) => {
            let Some(summary) = summary else {
                html.push_str("<p class=state><b>Starting</b></p>");
                return;
            };
            summary.render_activity(html, now, zone);
            return;
        }
        ("done", _) => {
            let results = plan
                .and_then(|plan| plan.output.as_deref())
                .map(|output| ("Results in", output.to_string_lossy().into_owned()));
            ("Finished.".to_owned(), results.into_iter().collect(), false)
        }
        ("stopped", _) => ("Stopped.".to_owned(), vec![resume], false),
        ("login-required", _) => (
            "The agent's sign-in has expired.".to_owned(),
            vec![("Sign in", format!("agentbox login {path}")), resume],
            false,
        ),
        (_, Some(75)) => (
            "Stopped after its last allowed turn without finishing.".to_owned(),
            vec![resume],
            false,
        ),
        (_, code) => {
            let code = code.map_or_else(String::new, |code| format!(" with code {code}"));
            (
                format!("Exited{code}."),
                vec![("Read the log", format!("agentbox logs {path}")), resume],
                true,
            )
        }
    };
    let _ = write!(html, "<p class=state><b>{}</b></p>", escape(&headline));
    if exited && let Some(summary) = summary {
        let mut problems = Vec::new();
        if let Some(error) = &summary.turn_error {
            problems.push(("Last turn failed", error_headline(error), error.as_str()));
        }
        if let Some(message) = &summary.sandbox_message {
            problems.push((
                "Sandbox's last message",
                first_line(message),
                message.as_str(),
            ));
        }
        render_problems(html, &problems);
    }
    render_steps(html, &steps);
}

/// Append each failure with what it is, as a headline that expands to its
/// whole text.
fn render_problems(html: &mut String, problems: &[(&str, String, &str)]) {
    if problems.is_empty() {
        return;
    }
    html.push_str("<div class=problems>");
    for (label, headline, text) in problems {
        let _ = write!(html, "<div><span class=label>{label}</span><div>");
        render_text(html, headline, text, None);
        html.push_str("</div></div>");
    }
    html.push_str("</div>");
}

/// Append the commands or folders that come next, each with what it is
/// for.
fn render_steps(html: &mut String, steps: &[(&str, String)]) {
    if steps.is_empty() {
        return;
    }
    html.push_str("<dl class=steps>");
    for (label, value) in steps {
        let _ = write!(
            html,
            "<dt>{label}</dt><dd><code class=copy>{}</code></dd>",
            escape(value)
        );
    }
    html.push_str("</dl>");
}

/// Append the agent's PROGRESS.md lines as a timeline: the last
/// [`PROGRESS_SHOWN`], newest last, with the earlier ones collapsed above
/// them. Times are shown relative to `now` and in `zone`.
fn render_progress(html: &mut String, progress: &str, now: u64, zone: &TimeZone) {
    html.push_str(
        "<div class=card><h3>Progress</h3><p class=sub>What the agent wrote to \
         <code>PROGRESS.md</code>, newest last</p>",
    );
    let lines: Vec<_> = progress.lines().collect();
    let (earlier, latest) = lines.split_at(lines.len().saturating_sub(PROGRESS_SHOWN));
    if !earlier.is_empty() {
        let entries = if earlier.len() == 1 {
            "entry"
        } else {
            "entries"
        };
        let _ = write!(
            html,
            "<details class=earlier data-key=progress><summary>Show {} earlier {entries}\
             </summary><ol class=\"timeline scroll\">",
            earlier.len()
        );
        for line in earlier {
            render_progress_line(html, line, now, zone);
        }
        html.push_str("</ol></details>");
    }
    html.push_str("<ol class=\"timeline latest\">");
    for line in latest {
        render_progress_line(html, line, now, zone);
    }
    html.push_str("</ol></div>");
}

/// Append a PROGRESS.md line as a timeline entry. A leading RFC 3339 time
/// moves to its own column, shown relative to `now` and in `zone`.
fn render_progress_line(html: &mut String, line: &str, now: u64, zone: &TimeZone) {
    let (time, text) = split_time(line).map_or((String::new(), line), |(time, text)| {
        (format_time(time, now, zone, false), text)
    });
    let _ = write!(
        html,
        "<li><time>{time}</time><span>{}</span></li>",
        escape(text)
    );
}

/// Split a line that starts with an RFC 3339 time and a space into the
/// time, in Unix seconds, and the rest.
fn split_time(line: &str) -> Option<(u64, &str)> {
    let (first, rest) = line.split_once(' ')?;
    let time: Timestamp = first.parse().ok()?;
    let rest = rest.trim_start();
    (!rest.is_empty()).then_some((u64::try_from(time.as_second()).ok()?, rest))
}

/// Append meters for the VM's host CPU and memory use and its disk image's
/// size and growth against the plan's limits. CPU use that awaits its
/// second sample shows as being measured.
fn render_vm(html: &mut String, usage: &VmUse, plan: &Request) {
    html.push_str("<div class=card><h3>VM</h3><p class=sub>Measured on the host</p>");
    let cpus = plan
        .cpus
        .map_or_else(|| "one core".to_owned(), |cpus| format!("{cpus} vCPUs"));
    // CPU use needs two samples, so a VM found by the first sample shows
    // that it is being measured.
    let cpu_note = if usage.cpu.is_none() && usage.memory.is_some() {
        format!("measuring… · of {cpus}")
    } else {
        format!("of {cpus}")
    };
    render_meter(html, "CPU", usage.cpu, "", &cpu_note);
    let memory = fraction(usage.memory, plan.memory_gib);
    let memory_note = join_notes(&[
        format_size(usage.memory, plan.memory_gib),
        "includes the guest's file cache".to_owned(),
    ]);
    render_meter(html, "Memory", memory, "plain", &memory_note);
    let growth = usage
        .disk_growth
        .map_or_else(String::new, |(bytes, seconds)| {
            let grown = gib(bytes);
            let span = format_duration(seconds);
            // A growth that rounds to 0.0 GiB reads as unchanged.
            if grown < 0.05 {
                format!("unchanged in the last {span}")
            } else {
                format!("grew {grown:.1} GiB in the last {span}")
            }
        });
    let disk = fraction(usage.disk, plan.disk_gib);
    let disk_note = join_notes(&[
        format_size(usage.disk, plan.disk_gib),
        growth,
        "never shrinks, so the guest may have more free space".to_owned(),
    ]);
    render_meter(html, "Disk image", disk, level(disk), &disk_note);
    html.push_str("</div>");
}

/// Append a named meter: the used fraction as a percentage and a bar with
/// the colour `class`, then `note`. Without a fraction, only the name and
/// note show.
fn render_meter(html: &mut String, name: &str, used: Option<f64>, class: &str, note: &str) {
    let _ = write!(
        html,
        "<div class=meter><div class=row><span>{}</span>",
        escape(name)
    );
    match used {
        Some(used) => {
            let percent = percent(used);
            let class = if class.is_empty() {
                String::new()
            } else {
                format!(" class={class}")
            };
            let _ = write!(
                html,
                "<span>{percent:.0}%</span></div><div class=bar>\
                 <span{class} style=\"width:{percent:.0}%\"></span></div>"
            );
        }
        None => html.push_str("</div>"),
    }
    let _ = write!(html, "<div class=note>{}</div></div>", escape(note));
}

/// Name the bar colour of a quota or disk image: amber from [`WARN_USE`],
/// red from [`FULL_USE`], else the default.
fn level(used: Option<f64>) -> &'static str {
    match used {
        Some(used) if used >= FULL_USE => "full",
        Some(used) if used >= WARN_USE => "warn",
        _ => "",
    }
}

/// Append an unfinished subagent or background command as a table row with
/// what it is, a subagent's `model`, and what it last did. While the run is
/// `running`, add how long it has run at `now`, else how long ago it
/// started.
fn render_running_task(
    html: &mut String,
    task: &BackgroundTask,
    model: Option<&str>,
    now: u64,
    running: bool,
) {
    html.push_str("<tr>");
    task.render_kind(html);
    html.push_str("<td>");
    task.render_what(html, model);
    if let Some(progress) = &task.progress {
        let _ = write!(html, "<div class=note>Now: {}</div>", escape(progress));
    }
    let timing = task.started.map_or_else(String::new, |time| {
        if running {
            format_duration(now.saturating_sub(time))
        } else {
            format!("started {}", format_age(time, now))
        }
    });
    let _ = write!(html, "</td><td class=\"fit dim\">{timing}</td></tr>");
}

/// Append a finished subagent or background command as a table row with
/// what it was, a subagent's `model`, why it failed, its final state, how
/// long it ran, and when it ended relative to `now`.
fn render_finished_task(html: &mut String, task: &BackgroundTask, model: Option<&str>, now: u64) {
    let status = task.status.as_deref().unwrap_or("finished");
    let (row, result) = match status {
        "failed" => (" class=failed", "error"),
        "completed" => ("", "ok"),
        _ => ("", "dim"),
    };
    let _ = write!(html, "<tr{row}>");
    task.render_kind(html);
    html.push_str("<td>");
    task.render_what(html, model);
    if let Some(failure) = &task.failure {
        html.push_str("<div class=error>");
        render_text(html, &error_headline(failure), failure, None);
        html.push_str("</div>");
    }
    let ran = task
        .started
        .zip(task.ended)
        .map_or_else(String::new, |(started, ended)| {
            format_duration(ended.saturating_sub(started))
        });
    let ended = task
        .ended
        .map_or_else(String::new, |time| format_age(time, now));
    let _ = write!(
        html,
        "</td><td class=fit><span class={result}>{}</span></td><td class=\"fit dim\">{ran}\
         </td><td class=\"fit dim\">{ended}</td></tr>",
        escape(status)
    );
}

impl BackgroundTask {
    /// Append a table cell with a label for the kind of task.
    fn render_kind(&self, html: &mut String) {
        html.push_str(if self.subagent {
            "<td class=fit><span class=\"kind subagent\">Subagent</span></td>"
        } else {
            "<td class=fit><span class=kind>Command</span></td>"
        });
    }

    /// Append what the task is: a subagent's name and `model`, or a
    /// command.
    fn render_what(&self, html: &mut String, model: Option<&str>) {
        let Some(description) = &self.description else {
            return;
        };
        if !self.subagent {
            render_command(html, description);
            return;
        }
        let _ = write!(html, "<span class=name>{}</span>", escape(description));
        if let Some(model) = model {
            let _ = write!(html, "<span class=chip>{}</span>", escape(model));
        }
    }
}

/// Append one tool call as a table row: how long before `now` it ran, who
/// made it, the tool unless it is a shell command, what it ran, how many
/// times in a row when `count` is above 1, and a failed call's error. A call
/// older than [`STALE_SECONDS`] is greyed out.
fn render_tool_call(html: &mut String, call: &ToolCall, count: usize, now: u64) {
    let classes = [
        call.error.is_some().then_some("failed"),
        call.at
            .filter(|time| now.saturating_sub(*time) > STALE_SECONDS)
            .map(|_| "old"),
    ];
    let classes: Vec<_> = classes.into_iter().flatten().collect();
    let row = if classes.is_empty() {
        String::new()
    } else {
        format!(" class=\"{}\"", classes.join(" "))
    };
    let age = call
        .at
        .map_or_else(String::new, |time| format_age(time, now));
    let _ = write!(
        html,
        "<tr{row}><td class=\"fit dim\">{age}</td><td class=\"fit dim\">{}</td><td>",
        escape(&call.agent)
    );
    if call.tool != "Bash" {
        let _ = write!(html, "<span class=tool>{}</span>", escape(&call.tool));
    }
    if let Some(command) = &call.command {
        render_command(html, command);
    }
    if count > 1 {
        let _ = write!(html, " <span class=tool>×{count}</span>");
    }
    if let Some(error) = &call.error {
        html.push_str("<div class=error>");
        render_text(html, &error_headline(error), error, None);
        html.push_str("</div>");
    }
    html.push_str("</td></tr>");
}

/// Append a command without a leading `cd`, with the directory it changed
/// to on the same line.
fn render_command(html: &mut String, command: &str) {
    let Some((directory, rest)) = split_cd(command) else {
        render_text(html, &first_line(command), command, None);
        return;
    };
    render_text(
        html,
        &first_line(rest),
        rest,
        Some(&format!("in {directory}")),
    );
}

/// Append `headline` as code, followed by `note` when given, that expands
/// to the whole of `text` when `text` holds more.
fn render_text(html: &mut String, headline: &str, text: &str, note: Option<&str>) {
    let text = text.trim();
    let note = note.map_or_else(String::new, |note| {
        format!(" <span class=note>{}</span>", escape(note))
    });
    if headline == text {
        let _ = write!(html, "<code>{}</code>{note}", escape(headline));
        return;
    }
    let _ = write!(
        html,
        "<details><summary><code>{}</code> …{note}</summary><pre class=scroll>{}</pre></details>",
        escape(headline),
        escape(text)
    );
}

/// Format `time`, in Unix seconds, as a time of day in `zone`, with seconds
/// when `seconds` is set. A time on another day than `now` also shows its
/// date. A time out of range shows nothing.
fn format_time(time: u64, now: u64, zone: &TimeZone, seconds: bool) -> String {
    let (Some(time), Some(now)) = (zoned(time, zone), zoned(now, zone)) else {
        return String::new();
    };
    let clock = if seconds { "%-I:%M:%S %p" } else { "%-I:%M %p" };
    if time.date() == now.date() {
        return time.strftime(clock).to_string();
    }
    time.strftime(&format!("%b %-d, {clock}")).to_string()
}

/// Return `time`, in Unix seconds, in `zone`, or `None` when it is out of
/// range.
fn zoned(time: u64, zone: &TimeZone) -> Option<ZonedDateTime> {
    let time = Timestamp::from_second(i64::try_from(time).ok()?).ok()?;
    Some(time.to_zoned_datetime(zone.clone()))
}

/// Describe a supervisor phase, provider event or tool name in words.
fn describe_activity(activity: &str) -> String {
    let text = match activity {
        "" | "running" | "continuing" => "Starting a turn",
        "waiting_for_limit" => "Waiting for the usage limit to reset",
        "retry" => "Waiting to retry after a failed turn",
        "stalled" => "Paused because recent turns made no progress",
        "turn_failed" => "The turn failed",
        "turn_timeout" => "The turn reached its time limit",
        "login_required" => "The agent's sign-in has expired",
        "done" => "Finished",
        "session started" => "Starting the agent",
        "turn ended" => "The turn ended",
        "responding" | "reasoning" | "agent_message" => "Thinking and writing",
        "Bash" | "command_execution" => "Running a shell command",
        "Read" => "Reading a file",
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "file_change" => "Editing files",
        "Grep" | "Glob" => "Searching files",
        "Agent" | "Task" => "Starting a subagent",
        "WebFetch" | "WebSearch" | "web_search" => "Searching the web",
        "TodoWrite" | "todo_list" => "Updating its plan",
        "working" => "Working",
        tool => return format!("Using {tool}"),
    };
    text.to_owned()
}

/// Name a run phase for people.
fn phase_label(phase: &str) -> &str {
    match phase {
        "running" => "Running",
        "done" => "Done",
        "stopped" => "Stopped",
        "login-required" => "Sign-in required",
        "exited" => "Exited",
        other => other,
    }
}

/// Name a provider quota window for people.
fn quota_name(window: &str) -> String {
    match window {
        "five_hour" => "5-hour limit".into(),
        "seven_day" => "Weekly limit".into(),
        other => other.replace('_', " "),
    }
}

/// Return the task directory's name, or its whole path when it has none.
fn task_name(task: &Path) -> String {
    task.file_name()
        .unwrap_or(task.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Split a command that starts with `cd <directory>` followed by `&&`, `;`
/// or a new line into the directory and the rest. A directory with spaces
/// or quotes is not split off.
fn split_cd(command: &str) -> Option<(&str, &str)> {
    let rest = command
        .trim_start()
        .strip_prefix("cd ")?
        .trim_start_matches(' ');
    let end = rest
        .find(|ch: char| ch.is_whitespace() || ch == ';')
        .unwrap_or(rest.len());
    let (directory, after) = rest.split_at(end);
    let after = after.trim_start_matches(' ');
    let after = after
        .strip_prefix("&&")
        .or_else(|| after.strip_prefix(';'))
        .or_else(|| after.strip_prefix('\n'))?
        .trim_start();
    let plain = !directory.is_empty() && !directory.contains(['"', '\'']);
    (plain && !after.is_empty()).then_some((directory, after))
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

/// Summarize a failure's output in one line, cut to [`LINE_CHARS`]. Shell
/// output starts with its exit code and ends with the error, so it shows
/// both. Other output shows its first line.
fn error_headline(error: &str) -> String {
    let mut lines = error.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let Some(code) = first.strip_prefix("Exit code ") else {
        return cut(first, LINE_CHARS);
    };
    let headline = match lines.next_back() {
        Some(last) => format!("exit {code}: {last}"),
        None => format!("exit {code}"),
    };
    cut(&headline, LINE_CHARS)
}

/// Return the first line of `text`, trimmed and cut to [`LINE_CHARS`].
fn first_line(text: &str) -> String {
    cut(text.trim().lines().next().unwrap_or_default(), LINE_CHARS)
}

/// Return the first `chars` characters of `text`.
fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// Describe the age of the newest call at `now` for a section summary, or
/// nothing when its time is unknown.
fn latest_age(call: &ToolCall, now: u64) -> String {
    call.at.map_or_else(String::new, |time| {
        format!(" · latest {}", format_age(time, now))
    })
}

/// Describe a size in bytes against a limit in GiB.
fn format_size(bytes: Option<u64>, limit: Option<u16>) -> String {
    let size = bytes.map_or_else(String::new, |bytes| format!("{:.1} GiB", gib(bytes)));
    let limit = limit.map_or_else(String::new, |limit| format!(" of {limit} GiB"));
    size + &limit
}

/// Describe how long until `time`, in Unix seconds, from `now`.
fn format_wait(time: u64, now: u64) -> String {
    match time.checked_sub(now).filter(|wait| *wait > 0) {
        Some(wait) => format!("in {}", format_duration(wait)),
        None => "now".into(),
    }
}

/// Describe how long ago `time`, in Unix seconds, was at `now`. A time
/// after `now`, from clock skew, counts as now.
fn format_age(time: u64, now: u64) -> String {
    format!("{} ago", format_duration(now.saturating_sub(time)))
}

/// Describe a duration in seconds with its two largest units, rounded down.
fn format_duration(seconds: u64) -> String {
    let (days, hours, minutes) = (
        seconds / 86_400,
        seconds % 86_400 / 3600,
        seconds % 3600 / 60,
    );
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds} s"),
        (0, 0, _) => format!("{minutes} min"),
        (0, _, _) => format!("{hours} h {minutes} min"),
        _ => format!("{days} d {hours} h"),
    }
}

/// Return the fraction of a limit in GiB that `bytes` use, when both are
/// known.
fn fraction(bytes: Option<u64>, limit: Option<u16>) -> Option<f64> {
    Some(gib(bytes?) / f64::from(limit?))
}

/// Join the non-empty notes with a separator.
fn join_notes(notes: &[String]) -> String {
    let notes: Vec<_> = notes
        .iter()
        .map(String::as_str)
        .filter(|note| !note.is_empty())
        .collect();
    notes.join(" · ")
}

/// Convert a used fraction to a percentage between 0 and 100.
fn percent(used: f64) -> f64 {
    (used * 100.0).clamp(0.0, 100.0)
}

/// Convert bytes to GiB.
fn gib(bytes: u64) -> f64 {
    // Precision loss starts above 2^53 bytes, far beyond any VM's size.
    #[allow(clippy::cast_precision_loss)]
    let bytes = bytes as f64;
    bytes / GIB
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
mod tests;
