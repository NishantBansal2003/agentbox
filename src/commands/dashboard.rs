//! Serve a local dashboard for retained Gondolin runs.

use super::CommandError;
use crate::runner::{LogEvent, TokenUsage};
use crate::runs::{self, RunState, Status};
use crate::vm::{GondolinError, Request};
use clap::Args;
use std::collections::{BTreeMap, HashMap, VecDeque};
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
/// Number of recent tool calls kept and shown for each task.
const RECENT_TOOLS: usize = 10;
/// Number of recent failed tool calls kept and shown for each task.
const RECENT_ERRORS: usize = 5;
/// Longest command kept for a tool call, in characters. Longer ones are cut.
const COMMAND_CHARS: usize = 2000;
/// Longest error output kept for a failed tool call, in characters.
const ERROR_CHARS: usize = 500;
/// Longest first line shown before a command or error is expanded.
const LINE_CHARS: usize = 120;
/// Number of finished subagents and background commands kept and shown.
const FINISHED_TASKS: usize = 5;
/// Bytes in one GiB, for memory and disk sizes.
const GIB: f64 = 1_073_741_824.0;
/// Page head. The page reloads every 3 seconds, except while a command or
/// error is expanded, since a reload would close it. Without scripts, it
/// always reloads. The page loads nothing from the network.
const HEAD: &str = "<!doctype html><meta charset=utf-8>\
<noscript><meta http-equiv=refresh content=3></noscript>\
<title>Agentbox</title><script>\
setInterval(() => { if (!document.querySelector('details[open]')) location.reload(); }, 3000);\
document.addEventListener('toggle', () => document.body.classList.toggle(\
'paused', document.querySelector('details[open]') !== null), true);\
</script>";
/// Page style.
const STYLE: &str = "<style>\
body{font:15px/1.45 system-ui,sans-serif;margin:24px auto;max-width:1000px;\
padding:0 16px;color:#1d1d1f;background:#f5f5f7}\
h1{font-size:22px;margin:0 0 16px}\
section{background:#fff;border:1px solid #ddd;border-radius:10px;\
padding:16px 20px;margin-bottom:16px}\
h2{font-size:15px;margin:0 0 8px;word-break:break-all}\
h3{font-size:13px;margin:16px 0 6px;color:#555;text-transform:uppercase}\
pre{background:#f0f0f2;border-radius:6px;padding:8px 10px;margin:0;\
white-space:pre-wrap}\
table{border-collapse:collapse;width:100%}\
th,td{text-align:left;padding:4px 8px;border-bottom:1px solid #eee}\
th{font-weight:600;color:#555}\
td.fit{width:1%;white-space:nowrap}\
td.agent{color:#555;font-size:13px}\
code,td pre{font:13px ui-monospace,monospace;word-break:break-all}\
td pre{margin-top:6px;max-height:320px;overflow:auto}\
summary{cursor:pointer}\
tr.failed td{background:#fdecea}\
.bar{background:#e5e5ea;border-radius:4px;height:8px;width:160px}\
.bar span{display:block;background:#0a84ff;border-radius:4px;height:8px}\
.blocker{background:#fff4e5;border:1px solid #f5a623;border-radius:8px;\
padding:10px 12px;margin:10px 0}\
.blocker pre{background:none;padding:0;margin-top:4px}\
.note{color:#555;font-size:13px;margin:4px 0}\
#paused{display:none;position:sticky;top:0;background:#fff4e5;\
border:1px solid #f5a623;border-radius:6px;padding:4px 10px}\
.paused #paused{display:block}\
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
    /// Cumulative token counts grouped by model name.
    usage_by_model: BTreeMap<String, TokenTotals>,
    /// Session model used when a turn reports usage without naming a model.
    active_model: String,
    /// Latest supervisor phase or provider activity rendered on the page.
    activity: String,
    /// Next retry reported by the supervisor, in Unix seconds.
    retry_at: Option<u64>,
    /// Latest usage reported for each provider quota window, by name.
    quotas: BTreeMap<String, Quota>,
    /// The last tool calls, oldest first, at most [`RECENT_TOOLS`].
    recent_tools: VecDeque<ToolCall>,
    /// The last failed tool calls, oldest first, at most [`RECENT_ERRORS`].
    recent_errors: VecDeque<ToolCall>,
    /// Failed tool calls seen in the whole log.
    failed_calls: u64,
    /// Number of the supervisor's current turn.
    turn: Option<u16>,
    /// Time the current provider session started, in Unix seconds.
    turn_started: Option<u64>,
    /// Time the log last changed, in Unix seconds.
    last_output: Option<u64>,
    /// Running subagents and background commands, and the last
    /// [`FINISHED_TASKS`] finished ones, in start order.
    tasks: Vec<BackgroundTask>,
}

/// Latest report for one provider quota window.
#[derive(Default)]
struct Quota {
    /// Fraction of the window used, where 1 is the whole quota.
    used: Option<f64>,
    /// Reset time in Unix seconds.
    reset: Option<u64>,
}

/// One tool call shown under recent activity or recent errors.
#[derive(Clone)]
struct ToolCall {
    /// Whether a subagent, not the lead agent, made the call.
    subagent: bool,
    /// Tool name, such as `Bash` or `Agent`.
    tool: String,
    /// Provider ID that the call's result refers to.
    id: Option<String>,
    /// What the call runs or works on, cut to [`COMMAND_CHARS`].
    command: Option<String>,
    /// Error output of a failed call, cut to [`ERROR_CHARS`].
    error: Option<String>,
}

/// A subagent or background command that Claude reported starting.
struct BackgroundTask {
    /// Claude's ID for the task, which its finish event repeats.
    id: String,
    /// Whether the task is a subagent rather than a background command.
    subagent: bool,
    /// The subagent's description or the command, cut to [`COMMAND_CHARS`].
    description: Option<String>,
    /// Start time in Unix seconds.
    started: Option<u64>,
    /// Whether Claude reported the task finished.
    finished: bool,
    /// Final state Claude reported, such as `completed`.
    status: Option<String>,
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
    caches: &mut HashMap<PathBuf, TaskCache>,
) -> Result<String, CommandError> {
    let tasks = task.map_or_else(runs::registered_tasks, |task| Ok(vec![task.clone()]))?;
    // A clock before 1970 shows every reset as due.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let mut html = format!(
        "{HEAD}{STYLE}<h1>Agentbox</h1><p id=paused class=note>Auto-refresh is \
         paused while a command or error is open. Close it to resume.</p>"
    );
    if tasks.is_empty() {
        html.push_str("<p>No retained runs.</p>");
    }
    for task in tasks {
        let _ = write!(
            html,
            "<section><h2>{}</h2>",
            escape(&task.to_string_lossy())
        );
        let status = Status::read(&task);
        let running = status
            .as_ref()
            .is_ok_and(|status| status.phase() == "running");
        render_status(&mut html, status);
        let state = RunState::of_task(&task);
        let plan = state.as_ref().ok().and_then(|state| state.plan().ok());
        let cache = caches.entry(task).or_default();
        let log = state.and_then(|state| state.open_log()).ok();
        let summary = log
            .and_then(|log| cache.log.update(log).ok())
            .map(|()| &cache.log.summary);
        if let Some(summary) = summary {
            summary.render_activity(&mut html, now);
        }
        if let Some(plan) = &plan {
            if let Ok(Some((progress, modified))) = runs::read_progress(plan.output.as_deref()) {
                render_progress(&mut html, &progress, modified, now);
            }
            if let (true, Some(disk)) = (running, &plan.disk) {
                let usage = cache.vm.sample(disk, plan.cpus);
                render_vm(&mut html, &usage, plan);
            }
        }
        if let Some(summary) = summary {
            summary.render_details(&mut html, now);
        }
        html.push_str("</section>");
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
        let metadata = log.metadata()?;
        if metadata.len() < self.offset {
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
                self.turn = log_event.turn;
            }
            return;
        }
        if !log_event.is_provider_event() {
            return;
        }
        match log_event.event_type.as_deref() {
            Some("rate_limit_event") => self.record_quotas(log_event),
            Some("result" | "turn.completed") => {
                self.record_turn_usage(log_event);
                self.activity = "turn ended".into();
            }
            Some("system" | "thread.started") if log_event.is_session_start() => {
                log_event
                    .model
                    .as_deref()
                    .unwrap_or_default()
                    .clone_into(&mut self.active_model);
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
                        subagent: false,
                        tool: item.to_owned(),
                        id: None,
                        command: None,
                        error: None,
                    });
                }
            }
            Some("assistant") => {
                let Some(tool) = log_event.assistant_tool() else {
                    self.activity = "responding".into();
                    return;
                };
                self.activity = tool.into();
                self.record_tool_call(ToolCall {
                    subagent: log_event.is_subagent_event(),
                    tool: tool.to_owned(),
                    id: log_event.assistant_tool_id().map(str::to_owned),
                    command: log_event
                        .assistant_tool_command()
                        .map(|text| cut(text, COMMAND_CHARS)),
                    error: None,
                });
            }
            Some("user") => {
                for (id, output) in log_event.tool_errors() {
                    self.record_tool_error(log_event.is_subagent_event(), id, &output);
                }
            }
            _ => {}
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

    /// Track a subagent or background command that Claude starts or
    /// finishes, keeping at most [`FINISHED_TASKS`] finished ones. Other
    /// tasks, such as foreground commands, are ignored.
    fn record_task(&mut self, log_event: &LogEvent) {
        if let Some((id, kind, description)) = log_event.task_started() {
            let subagent = match kind {
                "local_agent" => true,
                "local_bash" => false,
                _ => return,
            };
            self.tasks.push(BackgroundTask {
                id: id.to_owned(),
                subagent,
                description: description.map(|text| cut(text, COMMAND_CHARS)),
                started: log_event.written_at(),
                finished: false,
                status: None,
            });
            return;
        }
        let Some((id, status)) = log_event.task_finished() else {
            return;
        };
        let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) else {
            return;
        };
        task.finished = true;
        task.status = status.map(str::to_owned);
        let finished = self.tasks.iter().filter(|task| task.finished).count();
        let mut extra = finished.saturating_sub(FINISHED_TASKS);
        self.tasks.retain(|task| {
            let drop = task.finished && extra > 0;
            extra -= usize::from(drop);
            !drop
        });
    }

    /// Add a tool call to recent activity, dropping the oldest beyond
    /// [`RECENT_TOOLS`].
    fn record_tool_call(&mut self, call: ToolCall) {
        if self.recent_tools.len() == RECENT_TOOLS {
            self.recent_tools.pop_front();
        }
        self.recent_tools.push_back(call);
    }

    /// Mark the recent call with this ID as failed and add it to recent
    /// errors, dropping the oldest beyond [`RECENT_ERRORS`]. A call that
    /// already left recent activity is listed without its tool or command.
    fn record_tool_error(&mut self, subagent: bool, id: &str, output: &str) {
        self.failed_calls = self.failed_calls.saturating_add(1);
        let error = cut(output, ERROR_CHARS);
        let call = self
            .recent_tools
            .iter_mut()
            .rev()
            .find(|call| call.id.as_deref() == Some(id));
        let failed = match call {
            Some(call) => {
                call.error = Some(error);
                call.clone()
            }
            None => ToolCall {
                subagent,
                tool: "earlier call".into(),
                id: Some(id.to_owned()),
                command: None,
                error: Some(error),
            },
        };
        if self.recent_errors.len() == RECENT_ERRORS {
            self.recent_errors.pop_front();
        }
        self.recent_errors.push_back(failed);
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

    /// Append the activity, the turn, how long ago its provider session
    /// started and the log last changed, and the retry time, with times
    /// relative to `now`. A session restarts within a turn after a usage
    /// limit wait.
    fn render_activity(&self, html: &mut String, now: u64) {
        let _ = write!(html, "<p>Activity: {}</p>", escape(&self.activity));
        let turn = [
            self.turn.map(|turn| format!("Turn {turn}")),
            self.turn_started
                .map(|time| format!("session started {}", format_age(time, now))),
            self.last_output
                .map(|time| format!("last output {}", format_age(time, now))),
        ];
        let turn: Vec<_> = turn.into_iter().flatten().collect();
        if !turn.is_empty() {
            let _ = write!(html, "<p class=note>{}</p>", turn.join(" · "));
        }
        if let Some(timestamp) = self.retry_at {
            let _ = write!(html, "<p>Next turn {}</p>", format_wait(timestamp, now));
        }
    }

    /// Append running and finished subagents and background commands, quota
    /// usage, recent errors and tool calls, and token totals, with times
    /// relative to `now` in Unix seconds.
    fn render_details(&self, html: &mut String, now: u64) {
        if !self.tasks.is_empty() {
            let running = self.tasks.iter().filter(|task| !task.finished).count();
            let _ = write!(
                html,
                "<h3>Subagents and background commands ({running} running)</h3><table>"
            );
            let (finished, running): (Vec<_>, Vec<_>) =
                self.tasks.iter().partition(|task| task.finished);
            for task in running.iter().chain(finished.iter().rev()) {
                render_task(html, task, now);
            }
            html.push_str("</table>");
        }
        if !self.quotas.is_empty() {
            html.push_str(
                "<h3>Usage</h3><table><tr><th>Window</th><th>Used</th><th></th><th>Resets</th></tr>",
            );
            for (window, quota) in &self.quotas {
                let reset = quota
                    .reset
                    .map_or_else(String::new, |reset| format_wait(reset, now));
                let _ = write!(html, "<tr><td class=fit>{}</td>", escape(window));
                render_used(html, quota.used);
                let _ = write!(html, "<td>{reset}</td></tr>");
            }
            html.push_str("</table>");
        }
        if !self.recent_errors.is_empty() {
            let _ = write!(
                html,
                "<h3>Recent errors ({} failed tool calls)</h3><table>",
                self.failed_calls
            );
            for call in self.recent_errors.iter().rev() {
                render_tool_call(html, call);
            }
            html.push_str("</table>");
        }
        if !self.recent_tools.is_empty() {
            html.push_str("<h3>Recent tool calls</h3><table>");
            for call in self.recent_tools.iter().rev() {
                render_tool_call(html, call);
            }
            html.push_str("</table>");
        }
        if !self.usage_by_model.is_empty() {
            html.push_str(
                "<h3>Tokens</h3><table><tr><th>Model</th><th>Input</th><th>Output</th><th>Cached reads</th></tr>",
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

impl VmMonitor {
    /// Sample the QEMU process that runs `disk`, finding it again when the
    /// VM has restarted. CPU use needs two samples, so the first has none.
    /// `cpus` is the VM's vCPU count, or one core when unknown.
    fn sample(&mut self, disk: &Path, cpus: Option<u16>) -> VmUse {
        let disk_bytes = fs::metadata(disk)
            .ok()
            .map(|metadata| metadata.blocks().saturating_mul(512));
        self.pid = self
            .pid
            .filter(|pid| runs_disk(*pid, disk))
            .or_else(|| find_vm_process(disk));
        let Some(pid) = self.pid else {
            *self = Self::default();
            return VmUse {
                disk: disk_bytes,
                ..VmUse::default()
            };
        };
        let ticks = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| cpu_ticks(&stat));
        if let Some(ticks) = ticks {
            let now = Instant::now();
            if let Some((previous, at)) = self.last_cpu {
                self.cpu = cpu_fraction(
                    ticks.saturating_sub(previous),
                    now.duration_since(at),
                    rustix::param::clock_ticks_per_second(),
                    cpus.unwrap_or(1),
                );
            }
            self.last_cpu = Some((ticks, now));
        }
        VmUse {
            cpu: self.cpu,
            memory: fs::read_to_string(format!("/proc/{pid}/status"))
                .ok()
                .and_then(|status| resident_bytes(&status)),
            disk: disk_bytes,
        }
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
    (capacity > 0.0).then(|| ticks / capacity)
}

/// Append a task's status lines, with any blocker shown on its own above
/// them, or the reason the status cannot be read.
fn render_status(html: &mut String, status: Result<Status, GondolinError>) {
    let mut text = Vec::new();
    let status = status.and_then(|status| status.write(false, &mut text).map(|()| status));
    let status = match status {
        Ok(status) => status,
        Err(err) => {
            let _ = write!(html, "<pre>{}</pre>", escape(&err.to_string()));
            return;
        }
    };
    if let Some(blocker) = status.blocker() {
        let _ = write!(
            html,
            "<div class=blocker><b>Blocker</b><pre>{}</pre></div>",
            escape(blocker)
        );
    }
    let _ = write!(
        html,
        "<pre>{}</pre>",
        escape(&String::from_utf8_lossy(&text))
    );
}

/// Append the end of the agent's PROGRESS.md and how long ago it changed.
fn render_progress(html: &mut String, progress: &str, modified: Option<u64>, now: u64) {
    html.push_str("<h3>Progress</h3>");
    if let Some(time) = modified {
        let _ = write!(html, "<p class=note>Updated {}</p>", format_age(time, now));
    }
    let _ = write!(html, "<pre>{}</pre>", escape(progress));
}

/// Append the VM's CPU, memory and disk use against the plan's limits.
fn render_vm(html: &mut String, usage: &VmUse, plan: &Request) {
    let cpus = plan
        .cpus
        .map_or_else(|| "one core".to_owned(), |cpus| format!("{cpus} vCPUs"));
    html.push_str("<h3>VM</h3><table>");
    let _ = write!(html, "<tr><td class=fit>CPU</td>");
    render_used(html, usage.cpu);
    let _ = write!(html, "<td>of {cpus}</td></tr>");
    for (name, bytes, limit) in [
        ("Memory", usage.memory, plan.memory_gib),
        ("Disk", usage.disk, plan.disk_gib),
    ] {
        let _ = write!(html, "<tr><td class=fit>{name}</td>");
        let size = bytes.map(gib);
        let limit = limit.map(f64::from);
        render_used(html, size.zip(limit).map(|(size, limit)| size / limit));
        let size = size.map_or_else(String::new, |size| format!("{size:.1} GiB"));
        let limit = limit.map_or_else(String::new, |limit| format!(" of {limit} GiB"));
        let _ = write!(html, "<td>{size}{limit}</td></tr>");
    }
    html.push_str(
        "</table><p class=note>Measured on the host. Memory includes the guest's \
         file cache, and the disk image keeps space the guest has freed.</p>",
    );
}

/// Append a subagent or background command as a table row with what it is,
/// when it started and its final state.
fn render_task(html: &mut String, task: &BackgroundTask, now: u64) {
    let kind = if task.subagent { "subagent" } else { "command" };
    let state = if task.finished {
        task.status.as_deref().unwrap_or("finished")
    } else {
        "running"
    };
    let _ = write!(html, "<tr><td class=\"fit agent\">{kind}</td><td>");
    if let Some(description) = &task.description {
        render_text(html, description);
    }
    let started = task.started.map_or_else(String::new, |time| {
        format!("started {}", format_age(time, now))
    });
    let _ = write!(
        html,
        "</td><td class=fit>{}</td><td class=fit>{started}</td></tr>",
        escape(state)
    );
}

/// Append a window's used fraction as a percentage and a bar, or empty cells
/// when the provider reported no usage.
fn render_used(html: &mut String, used: Option<f64>) {
    let Some(used) = used else {
        html.push_str("<td class=fit></td><td class=fit></td>");
        return;
    };
    let percent = (used * 100.0).clamp(0.0, 100.0);
    let _ = write!(
        html,
        "<td class=fit>{percent:.0}%</td><td class=fit><div class=bar>\
         <span style=\"width:{percent:.0}%\"></span></div></td>"
    );
}

/// Append one tool call as a table row: who made it, the tool, and what it
/// ran, with the error output under it for a failed call.
fn render_tool_call(html: &mut String, call: &ToolCall) {
    let agent = if call.subagent { "subagent" } else { "lead" };
    let row = if call.error.is_some() {
        " class=failed"
    } else {
        ""
    };
    let _ = write!(
        html,
        "<tr{row}><td class=\"fit agent\">{agent}</td><td class=fit>{}</td><td>",
        escape(&call.tool)
    );
    if let Some(command) = &call.command {
        render_text(html, command);
    }
    if let Some(error) = &call.error {
        html.push_str("<div>Error: ");
        render_text(html, error);
        html.push_str("</div>");
    }
    html.push_str("</td></tr>");
}

/// Append text as its first line, cut to [`LINE_CHARS`], that expands to the
/// whole text when there is more of it.
fn render_text(html: &mut String, text: &str) {
    let text = text.trim();
    let first_line = text.lines().next().unwrap_or_default();
    let line = cut(first_line, LINE_CHARS);
    if line == text {
        let _ = write!(html, "<code>{}</code>", escape(&line));
        return;
    }
    let _ = write!(
        html,
        "<details><summary><code>{}</code> …</summary><pre>{}</pre></details>",
        escape(&line),
        escape(text)
    );
}

/// Return the first `chars` characters of `text`.
fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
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
