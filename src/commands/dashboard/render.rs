//! Render dashboard sections, activity history and resource measurements.

use super::monitor::VmUse;
use super::summary::{Activity, BackgroundTask, LINE_CHARS, RunSummary, ToolCall, cut};
use crate::runner::INCOMPLETE;
use crate::runner::events::SupervisorEvent;
use crate::runs::{Phase, Progress, Status};
use crate::vm::Request;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// Number of the last PROGRESS.md lines shown before earlier lines expand.
const PROGRESS_SHOWN: usize = 3;
/// Age in seconds after which a tool call or error is shown greyed out.
const STALE_SECONDS: u64 = 600;
/// Used fraction of a quota or disk image at which its bar turns amber.
const WARN_USE: f64 = 0.75;
/// Used fraction at which a bar turns red.
const FULL_USE: f64 = 0.9;
/// Bytes in one GiB, for memory and disk sizes.
const GIB: f64 = 1_073_741_824.0;

/// A headline figure in a task's header: what it is, its value and a note
/// under it.
pub struct Tile {
    /// What the figure is.
    label: &'static str,
    /// The figure.
    value: String,
    /// When it happened, or what it means.
    note: String,
}

/// Title the page after a single task and its phase, or count the running
/// tasks among `phases`, which holds each task's phase in order.
pub fn page_title(tasks: &[PathBuf], phases: &[Option<Phase>]) -> String {
    match (tasks, phases) {
        ([], _) => "Agentbox".to_owned(),
        ([task], [Some(phase)]) => format!("{} · {}", task_name(task), phase_label(*phase)),
        _ => {
            let running = phases
                .iter()
                .filter(|phase| **phase == Some(Phase::Running))
                .count();
            format!("Agentbox · {running} running")
        }
    }
}

impl RunSummary {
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
        if let Some(time) = self.activity.retry_at() {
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
        if matches!(
            self.activity,
            Activity::Supervisor(SupervisorEvent::WaitingForLimit { .. })
        ) && let Some((window, used)) = fullest
        {
            let _ = write!(
                html,
                " · {} {:.0}% used",
                escape(&quota_name(window)),
                percent(used)
            );
        }
        html.push_str("</p>");
        if matches!(
            self.activity,
            Activity::Supervisor(SupervisorEvent::Retry { .. })
        ) && let Some(error) = &self.turn_error
        {
            render_problems(
                html,
                &[("Last turn failed", error_headline(error), error.as_str())],
            );
        }
    }

    /// Append an alert while the supervisor runs its last allowed turn.
    pub fn render_last_turn_alert(&self, html: &mut String) {
        let Some(turn) = self.turn else {
            return;
        };
        if turn.number < turn.limit {
            return;
        }
        html.push_str(
            "<div class=alert><b>This is the last allowed turn.</b> If it fails or ends \
             without finishing, the run stops until it is resumed.</div>",
        );
    }

    /// Append an alert listing the subagents that failed in the current
    /// provider session, with when they ended relative to `now` and why.
    pub fn render_failed_subagents(&self, html: &mut String, now: u64) {
        let mut failed = self
            .tasks
            .iter()
            .filter(|task| task.subagent)
            .filter_map(|task| {
                let end = task.finished.as_ref()?;
                Some((task, end.ended, end.failure.as_deref()?))
            })
            .filter(|(_, ended, _)| {
                ended
                    .zip(self.turn_started)
                    .is_none_or(|(end, start)| end >= start)
            })
            .peekable();
        if failed.peek().is_none() {
            return;
        }
        html.push_str("<div class=alert><b>Subagents that failed in this session</b>");
        for (task, ended, failure) in failed {
            let name = task.description.as_deref().unwrap_or("subagent");
            let ended = ended.map_or_else(String::new, |time| {
                format!(" · ended {}", format_age(time, now))
            });
            let _ = write!(html, "<div>{}{ended}</div>", escape(name));
            render_error(html, failure);
        }
        html.push_str("</div>");
    }

    /// Append the subagents and background commands still running, or cut
    /// off when the run is not `running`, then, collapsed, the ones that
    /// finished and the recent tool calls, with times relative to `now`.
    pub fn render_work(&self, html: &mut String, now: u64, running: bool) {
        let (finished, unfinished): (Vec<_>, Vec<_>) =
            self.tasks.iter().partition(|task| task.finished.is_some());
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
            let failed = finished.iter().filter(|task| task.failed()).count();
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
            let age = latest.at.map_or_else(String::new, |time| {
                format!(" · latest {}", format_age(time, now))
            });
            let _ = write!(
                html,
                "<details class=card data-key=tools><summary><h3>Recent actions</h3>\
                 <span class=sub>Tool calls by the lead and subagents, newest first{age}\
                 </span></summary><table><tr><th>When</th><th>Who</th><th>What it ran</th>\
                 </tr>"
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
    pub fn render_quotas(&self, html: &mut String, now: u64, zone: &TimeZone) {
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
}

/// Append the task's name and phase, and when the agent last wrote output,
/// relative to `now`, marked live while the task runs.
pub fn render_header(
    html: &mut String,
    task: &Path,
    phase: Option<Phase>,
    summary: Option<&RunSummary>,
    now: u64,
) {
    let _ = write!(html, "<div class=top><h2>{}</h2>", escape(&task_name(task)));
    if let Some(phase) = phase {
        let _ = write!(
            html,
            "<span class=\"phase {}\">{}</span>",
            phase,
            phase_label(phase)
        );
    }
    if let Some(time) = summary.and_then(|summary| summary.last_output) {
        let live = if phase == Some(Phase::Running) {
            " on"
        } else {
            ""
        };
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
pub fn run_tiles(
    summary: Option<&RunSummary>,
    progress: Option<&Progress>,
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
            tiles.push(turn_tile(turn.number, turn.limit));
        }
        if let Some(time) = summary.turn_started
            && running
            && summary.activity.retry_at().is_none()
        {
            tiles.push(Tile {
                label: "Current session",
                value: format_duration(now.saturating_sub(time)),
                note: format!("started {}", format_time(time, now, zone, false)),
            });
        }
    }
    if let Some(time) = progress.and_then(|p| p.modified) {
        tiles.push(Tile {
            label: "Progress updated",
            value: format_age(time, now),
            note: format_time(time, now, zone, false),
        });
    }
    tiles
}

/// Describe the supervisor's `turn` and how many more its `limit` allows.
fn turn_tile(turn: u16, limit: u16) -> Tile {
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
pub fn render_tiles(html: &mut String, tiles: &[Tile]) {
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
pub fn render_settings(
    html: &mut String,
    task: &Path,
    plan: &Request,
    summary: Option<&RunSummary>,
) {
    let _ = write!(
        html,
        "<dl><dt>Task folder</dt><dd><code class=copy>{}</code></dd>",
        escape(&task.to_string_lossy())
    );
    if let Some(project) = plan.checkout.as_ref().or(plan.source.as_ref()) {
        let prefix = if plan.checkout.is_some() {
            ""
        } else {
            "copied from "
        };
        let _ = write!(
            html,
            "<dt>Project</dt><dd>{prefix}<code>{}</code></dd>",
            escape(&project.to_string_lossy())
        );
    }
    let background = plan.background.as_ref();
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
        .flat_map(|summary| summary.subagents.values().filter_map(|a| a.model.as_ref()))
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
pub fn render_state(
    html: &mut String,
    task: &Path,
    status: &Status,
    summary: Option<&RunSummary>,
    now: u64,
    zone: &TimeZone,
) {
    let path = task.to_string_lossy();
    let resume = ("Continue", format!("agentbox resume {path}"));
    let (headline, steps, exited) = match (status.phase(), status.exit_code()) {
        (Phase::Running, _) => {
            let Some(summary) = summary else {
                html.push_str("<p class=state><b>Starting</b></p>");
                return;
            };
            summary.render_activity(html, now, zone);
            return;
        }
        (Phase::Done, _) => (
            "Finished.".to_owned(),
            vec![("Results in", task.join("out").display().to_string())],
            false,
        ),
        (Phase::Stopped, _) => ("Stopped.".to_owned(), vec![resume], false),
        (Phase::LoginRequired, _) => (
            "The agent's sign-in has expired.".to_owned(),
            vec![("Sign in", format!("agentbox login {path}")), resume],
            false,
        ),
        (_, Some(INCOMPLETE)) => (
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
pub fn render_progress(html: &mut String, progress: &str, now: u64, zone: &TimeZone) {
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
pub fn render_vm(html: &mut String, usage: &VmUse, plan: &Request) {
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
    let growth = usage.disk_growth.map_or_else(String::new, |growth| {
        let grown = gib(growth.bytes);
        let span = format_duration(growth.seconds);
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
    task.open_row(html, model);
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
    let Some(end) = &task.finished else { return };
    let status = end.status.as_deref().unwrap_or("finished");
    let result = if task.failed() {
        "error"
    } else if status == "completed" {
        "ok"
    } else {
        "dim"
    };
    task.open_row(html, model);
    if let Some(failure) = &end.failure {
        render_error(html, failure);
    }
    let ran = task
        .started
        .zip(end.ended)
        .map_or_else(String::new, |(started, ended)| {
            format_duration(ended.saturating_sub(started))
        });
    let ended = end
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
    /// A failure need not include an explanation.
    fn failed(&self) -> bool {
        self.finished.as_ref().and_then(|end| end.status.as_deref()) == Some("failed")
    }

    /// Leave the description cell open for progress or a failure.
    fn open_row(&self, html: &mut String, model: Option<&str>) {
        html.push_str(if self.failed() {
            "<tr class=failed>"
        } else {
            "<tr>"
        });
        self.render_kind(html);
        html.push_str("<td>");
        self.render_what(html, model);
    }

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
    let old = call
        .at
        .is_some_and(|time| now.saturating_sub(time) > STALE_SECONDS);
    let row = match (call.error.is_some(), old) {
        (false, false) => "",
        (true, false) => " class=\"failed\"",
        (false, true) => " class=\"old\"",
        (true, true) => " class=\"failed old\"",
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
        render_error(html, error);
    }
    html.push_str("</td></tr>");
}

/// Show an expandable failure inside a task or tool row.
fn render_error(html: &mut String, error: &str) {
    html.push_str("<div class=error>");
    render_text(html, &error_headline(error), error, None);
    html.push_str("</div>");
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
pub fn format_time(time: u64, now: u64, zone: &TimeZone, seconds: bool) -> String {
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
fn describe_activity(activity: &Activity) -> String {
    use SupervisorEvent as Event;
    let text = match activity {
        Activity::Starting
        | Activity::Supervisor(Event::Running { .. } | Event::Continuing { .. }) => {
            "Starting a turn"
        }
        Activity::Supervisor(Event::WaitingForLimit { .. }) => {
            "Waiting for the usage limit to reset"
        }
        Activity::Supervisor(Event::Retry { .. }) => "Waiting to retry after a failed turn",
        Activity::Supervisor(Event::Stalled { .. }) => {
            "Paused because recent turns made no progress"
        }
        Activity::Supervisor(Event::TurnFailed { .. }) => "The turn failed",
        Activity::Supervisor(Event::TurnTimeout { .. }) => "The turn reached its time limit",
        Activity::Supervisor(Event::LoginRequired) => "The agent's sign-in has expired",
        Activity::Supervisor(Event::Done) => "Finished",
        Activity::SessionStarted => "Starting the agent",
        Activity::TurnEnded => "The turn ended",
        Activity::Responding => "Thinking and writing",
        Activity::Tool(tool) => match tool.as_str() {
            "reasoning" | "agent_message" => "Thinking and writing",
            "Bash" | "command_execution" => "Running a shell command",
            "Read" => "Reading a file",
            "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "file_change" => "Editing files",
            "Grep" | "Glob" => "Searching files",
            "Agent" | "Task" => "Starting a subagent",
            "WebFetch" | "WebSearch" | "web_search" => "Searching the web",
            "TodoWrite" | "todo_list" => "Updating its plan",
            "working" => "Working",
            tool => return format!("Using {tool}"),
        },
    };
    text.to_owned()
}

/// Name a run phase for people.
fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Running => "Running",
        Phase::Done => "Done",
        Phase::Stopped => "Stopped",
        Phase::LoginRequired => "Sign-in required",
        Phase::Exited => "Exited",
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
pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
