//! Prepare the dashboard's values for the HTML template.

use super::TaskCache;
use super::format::{
    Clock, describe_activity, error_headline, first_line, format_duration, format_size, fraction,
    gib, join_notes, level, percent, phase_label, quota_name, split_cd, split_time, task_name,
};
use super::monitor::VmUse;
use super::summary::{Activity, BackgroundTask, RunSummary, ToolCall};
use crate::runner::INCOMPLETE;
use crate::runner::events::SupervisorEvent;
use crate::runs::{self, Phase, Progress, RunState, Status};
use crate::vm::Request;
use askama::Template;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

/// Number of the last PROGRESS.md lines shown before earlier lines expand.
const PROGRESS_SHOWN: usize = 3;
/// Age in seconds after which a tool call or error is shown greyed out.
const STALE_SECONDS: u64 = 600;

/// A single refresh, including its local timestamp.
#[derive(Template)]
#[template(path = "dashboard.html")]
pub struct Page {
    title: String,
    tasks: Vec<Task>,
    updated: String,
    zone: String,
}

/// The task header is available even if its run cannot be read.
pub struct Task {
    folder: String,
    name: String,
    last_output: Option<String>,
    run: Result<Run, String>,
}

struct Run {
    phase: Phase,
    label: &'static str,
    running: bool,
    headline: String,
    detail: String,
    problems: Vec<(&'static str, Text)>,
    steps: Vec<(&'static str, String)>,
    tiles: Vec<Tile>,
    settings: Option<Settings>,
    blocker: Option<String>,
    last_turn: bool,
    failures: Vec<(String, Text)>,
    progress: Option<Timeline>,
    unfinished: Vec<Work>,
    finished: Vec<Work>,
    failed: String,
    tools: Vec<Action>,
    latest: String,
    quotas: Vec<Meter>,
    vm: Vec<Meter>,
}

struct Settings {
    project: Option<(&'static str, String)>,
    lead: Option<String>,
    models: BTreeSet<String>,
    effort: Option<String>,
}

struct Timeline {
    earlier: Vec<(String, String)>,
    latest: Vec<(String, String)>,
    caption: String,
}

struct Tile {
    label: &'static str,
    value: String,
    note: String,
}

struct Meter {
    name: String,
    value: Option<String>,
    class: &'static str,
    note: String,
}

struct Work {
    subagent: bool,
    name: Option<String>,
    model: Option<String>,
    command: Option<Text>,
    progress: Option<String>,
    time: String,
    result: &'static str,
    status: String,
    ended: String,
    error: Option<Text>,
}

struct Action {
    class: &'static str,
    age: String,
    agent: String,
    tool: Option<String>,
    command: Option<Text>,
    count: usize,
    error: Option<Text>,
}

struct Text {
    headline: String,
    full: Option<String>,
    note: Option<String>,
}

impl Page {
    /// Name a single task and its phase or count the running tasks.
    pub fn new(tasks: Vec<Task>, clock: &Clock) -> Self {
        let title = match tasks.as_slice() {
            [] => "Agentbox".to_owned(),
            [
                Task {
                    name, run: Ok(run), ..
                },
            ] => format!("{} · {}", name, run.label),
            _ => {
                let running = tasks.iter().filter(|task| task.running()).count();
                format!("Agentbox · {running} running")
            }
        };
        Self {
            title,
            tasks,
            updated: clock.time(clock.now, true),
            zone: clock
                .zone
                .iana_name()
                .unwrap_or("the machine's time zone")
                .to_owned(),
        }
    }
}

impl Task {
    /// A missing plan or log omits its details. A status error stays local
    /// to this section so the other tasks can still be monitored.
    pub fn read(task: &Path, cache: &mut TaskCache, clock: &Clock) -> Self {
        let status = Status::read(task);
        let state = RunState::of_task(task);
        let plan = state.as_ref().ok().and_then(|state| state.plan().ok());
        let summary = state
            .and_then(|state| state.open_log())
            .ok()
            .and_then(|log| cache.log.update(log.into_file()).ok())
            .map(|()| &cache.log.summary);
        let run = status.map_err(|err| err.to_string()).map(|status| {
            let progress = runs::read_progress(&task.join("out")).ok().flatten();
            let mut run = Run::new(
                task,
                status.phase(),
                status.exit_code(),
                summary,
                progress.as_ref(),
                clock,
            );
            run.blocker = status.blocker().map(str::to_owned);
            if let Some(plan) = plan {
                if run.running
                    && let Some(disk) = &plan.disk
                {
                    let usage = cache.vm.sample(disk, clock.now);
                    run.vm = vm_meters(&usage, &plan);
                }
                run.settings = Some(Settings::new(&plan, summary));
            }
            run
        });
        Self::new(task, summary, run, clock)
    }

    fn new(
        task: &Path,
        summary: Option<&RunSummary>,
        run: Result<Run, String>,
        clock: &Clock,
    ) -> Self {
        Self {
            folder: task.display().to_string(),
            name: task_name(task),
            last_output: summary
                .and_then(|s| s.last_output)
                .map(|time| clock.age(time)),
            run,
        }
    }

    fn running(&self) -> bool {
        self.run.as_ref().is_ok_and(|run| run.running)
    }
}

impl Run {
    fn new(
        task: &Path,
        phase: Phase,
        code: Option<u8>,
        summary: Option<&RunSummary>,
        progress: Option<&Progress>,
        clock: &Clock,
    ) -> Self {
        let running = phase == Phase::Running;
        let path = crate::commands::quote(task);
        let resume = ("Continue", format!("agentbox resume {path}"));
        let (headline, steps) = match phase {
            Phase::Running => (
                summary.map_or_else(|| "Starting".to_owned(), |s| describe_activity(&s.activity)),
                vec![],
            ),
            Phase::Done => (
                "Finished.".into(),
                vec![("Results in", task.join("out").display().to_string())],
            ),
            Phase::Stopped => ("Stopped.".into(), vec![resume]),
            Phase::LoginRequired => (
                "The agent's sign-in has expired.".into(),
                vec![("Sign in", format!("agentbox login {path}")), resume],
            ),
            Phase::Exited if code == Some(INCOMPLETE) => (
                "Stopped after its last allowed turn without finishing.".into(),
                vec![resume],
            ),
            Phase::Exited => (
                code.map_or_else(|| "Exited.".into(), |c| format!("Exited with code {c}.")),
                vec![("Read the log", format!("agentbox logs {path}")), resume],
            ),
        };
        let mut run = Self {
            phase,
            label: phase_label(phase),
            running,
            headline,
            steps,
            detail: String::new(),
            problems: vec![],
            tiles: run_tiles(summary, progress, running, clock),
            settings: None,
            blocker: None,
            last_turn: false,
            failures: vec![],
            progress: progress.map(|p| Timeline::new(&p.text, clock)),
            unfinished: vec![],
            finished: vec![],
            failed: String::new(),
            tools: vec![],
            latest: String::new(),
            quotas: vec![],
            vm: vec![],
        };
        if let Some(summary) = summary {
            run.add_summary(summary, code, clock);
        }
        run
    }

    fn add_summary(&mut self, summary: &RunSummary, code: Option<u8>, clock: &Clock) {
        if self.running {
            self.detail = activity_detail(summary, clock);
            self.last_turn = summary.turn.is_some_and(|t| t.number >= t.limit);
        }
        let exited = self.phase == Phase::Exited && code != Some(INCOMPLETE);
        let retry = self.running
            && matches!(
                summary.activity,
                Activity::Supervisor(SupervisorEvent::Retry { .. })
            );
        if (exited || retry)
            && let Some(error) = &summary.turn_error
        {
            self.problems.push(("Last turn failed", Text::error(error)));
        }
        if exited && let Some(message) = &summary.sandbox_message {
            self.problems.push((
                "Sandbox's last message",
                Text::new(first_line(message), message, None),
            ));
        }
        self.failures = summary
            .tasks
            .iter()
            .filter(|t| t.subagent)
            .filter_map(|t| failure(t, summary.turn_started, clock))
            .collect();
        for task in &summary.tasks {
            let row = Work::new(task, summary.task_model(task), self.running, clock);
            if task.finished.is_some() {
                self.finished.push(row);
            } else {
                self.unfinished.push(row);
            }
        }
        self.finished.reverse();
        self.failed = match self
            .finished
            .iter()
            .filter(|r| r.status == "failed")
            .count()
        {
            0 => "none failed".into(),
            n => format!("{n} failed"),
        };
        if let Some(time) = summary.recent_tools.back().and_then(|call| call.at) {
            self.latest = format!(" · latest {}", clock.age(time));
        }
        self.tools = summary
            .tool_rows()
            .into_iter()
            .map(|(call, count)| Action::new(call, count, clock))
            .collect();
        self.quotas = summary
            .quotas
            .iter()
            .map(|(window, quota)| {
                let expired = quota.has_reset(clock.now);
                let used = quota.used.filter(|_| !expired);
                let note = match quota.reset {
                    Some(reset) if expired => format!(
                        "reset at {} · waiting for a new report",
                        clock.time(reset, false)
                    ),
                    Some(reset) => format!(
                        "resets {} · {}",
                        clock.time(reset, false),
                        clock.wait(reset)
                    ),
                    None => String::new(),
                };
                Meter::new(quota_name(window), used, level(used), note)
            })
            .collect();
    }
}

impl Settings {
    fn new(plan: &Request, summary: Option<&RunSummary>) -> Self {
        let background = plan.background.as_ref();
        let project = plan
            .checkout
            .as_ref()
            .map(|p| ("", p))
            .or_else(|| plan.source.as_ref().map(|p| ("copied from ", p)))
            .map(|(prefix, p)| (prefix, p.display().to_string()));
        let lead = summary
            .and_then(|s| s.lead_model.clone())
            .or_else(|| background?.model.clone())
            .filter(|m| !m.is_empty());
        let models = summary
            .into_iter()
            .flat_map(|s| s.subagents.values().filter_map(|a| a.model.clone()))
            .collect();
        Self {
            project,
            lead,
            models,
            effort: background.and_then(|b| b.effort.clone()),
        }
    }
}

impl Timeline {
    fn new(progress: &str, clock: &Clock) -> Self {
        let mut earlier: Vec<_> = progress
            .lines()
            .map(|line| {
                split_time(line).map_or_else(
                    || (String::new(), line.to_owned()),
                    |(time, text)| (clock.time(time, false), text.to_owned()),
                )
            })
            .collect();
        let latest = earlier.split_off(earlier.len().saturating_sub(PROGRESS_SHOWN));
        let caption = match earlier.len() {
            1 => "Show 1 earlier entry".into(),
            n => format!("Show {n} earlier entries"),
        };
        Self {
            earlier,
            latest,
            caption,
        }
    }
}

impl Meter {
    fn new(name: String, used: Option<f64>, class: &'static str, note: String) -> Self {
        Self {
            name,
            value: used.map(|v| format!("{:.0}%", percent(v))),
            class,
            note,
        }
    }
}

impl Work {
    fn new(task: &BackgroundTask, model: Option<&str>, running: bool, clock: &Clock) -> Self {
        let end = task.finished.as_ref();
        let status = end.and_then(|e| e.status.as_deref()).unwrap_or("finished");
        let result = match status {
            "failed" => "error",
            "completed" => "ok",
            _ => "dim",
        };
        let time = match (task.started, end) {
            (Some(start), Some(end)) => end
                .ended
                .map_or_else(String::new, |at| format_duration(at.saturating_sub(start))),
            (Some(start), None) if running => format_duration(clock.now.saturating_sub(start)),
            (Some(start), None) => format!("started {}", clock.age(start)),
            _ => String::new(),
        };
        let (name, model, command) = match task.description.as_deref() {
            Some(name) if task.subagent => (Some(name.to_owned()), model.map(str::to_owned), None),
            Some(command) => (None, None, Some(Text::command(command))),
            None => (None, None, None),
        };
        Self {
            subagent: task.subagent,
            name,
            model,
            command,
            progress: task.progress.clone(),
            time,
            result,
            status: status.into(),
            ended: end
                .and_then(|e| e.ended)
                .map_or_else(String::new, |at| clock.age(at)),
            error: end.and_then(|e| e.failure.as_deref()).map(Text::error),
        }
    }
}

impl Action {
    fn new(call: &ToolCall, count: usize, clock: &Clock) -> Self {
        let old = call
            .at
            .is_some_and(|time| clock.now.saturating_sub(time) > STALE_SECONDS);
        let class = match (call.error.is_some(), old) {
            (false, false) => "",
            (true, false) => "failed",
            (false, true) => "old",
            (true, true) => "failed old",
        };
        Self {
            class,
            age: call.at.map_or_else(String::new, |time| clock.age(time)),
            agent: call.agent.clone(),
            tool: (call.tool != "Bash").then(|| call.tool.clone()),
            command: call.command.as_deref().map(Text::command),
            count,
            error: call.error.as_deref().map(Text::error),
        }
    }
}

impl Text {
    fn new(headline: String, text: &str, note: Option<String>) -> Self {
        let text = text.trim();
        Self {
            full: (headline != text).then(|| text.to_owned()),
            headline,
            note,
        }
    }

    fn command(command: &str) -> Self {
        let (text, note) = split_cd(command).map_or((command, None), |(dir, rest)| {
            (rest, Some(format!("in {dir}")))
        });
        Self::new(first_line(text), text, note)
    }

    fn error(error: &str) -> Self {
        Self::new(error_headline(error), error, None)
    }
}

/// Only a limit wait names the fullest quota that has not reset.
fn activity_detail(summary: &RunSummary, clock: &Clock) -> String {
    let Some(at) = summary.activity.retry_at() else {
        return String::new();
    };
    let mut detail = format!(
        " · next turn at {} ({})",
        clock.time(at, false),
        clock.wait(at)
    );
    if matches!(
        summary.activity,
        Activity::Supervisor(SupervisorEvent::WaitingForLimit { .. })
    ) {
        let fullest = summary
            .quotas
            .iter()
            .filter(|(_, quota)| !quota.has_reset(clock.now))
            .filter_map(|(window, quota)| Some((window, quota.used?)))
            .max_by(|left, right| left.1.total_cmp(&right.1));
        if let Some((window, used)) = fullest {
            let _ = write!(
                detail,
                " · {} {:.0}% used",
                quota_name(window),
                percent(used)
            );
        }
    }
    detail
}

/// Keep failures unless they are known to predate this session.
fn failure(task: &BackgroundTask, started: Option<u64>, clock: &Clock) -> Option<(String, Text)> {
    let end = task.finished.as_ref()?;
    let error = end.failure.as_deref()?;
    if end.ended.zip(started).is_some_and(|(at, start)| at < start) {
        return None;
    }
    let mut name = task
        .description
        .clone()
        .unwrap_or_else(|| "subagent".into());
    if let Some(at) = end.ended {
        let _ = write!(name, " · ended {}", clock.age(at));
    }
    Some((name, Text::error(error)))
}

/// Return the run's headline figures: when it started, its turn, how long
/// the current provider session has run, and when PROGRESS.md last changed,
/// using `clock` for ages and local times. The session shows only while a
/// `running` task is not waiting. A session restarts within a turn after a
/// usage limit wait.
fn run_tiles(
    summary: Option<&RunSummary>,
    progress: Option<&Progress>,
    running: bool,
    clock: &Clock,
) -> Vec<Tile> {
    let mut tiles = Vec::new();
    if let Some(summary) = summary {
        if let Some(time) = summary.run_started {
            tiles.push(Tile {
                label: "Run started",
                value: clock.age(time),
                note: clock.time(time, false),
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
                value: format_duration(clock.now.saturating_sub(time)),
                note: format!("started {}", clock.time(time, false)),
            });
        }
    }
    if let Some(time) = progress.and_then(|p| p.modified) {
        tiles.push(Tile {
            label: "Progress updated",
            value: clock.age(time),
            note: clock.time(time, false),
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

fn vm_meters(usage: &VmUse, plan: &Request) -> Vec<Meter> {
    /// Number of vCPUs Gondolin assigns when the task omits `limits.cpus`.
    const DEFAULT_CPUS: u16 = 2;
    let cpus = plan.cpus.unwrap_or(DEFAULT_CPUS);
    let cpu = usage.cpu.map(|cores| cores / f64::from(cpus));
    // CPU use needs two samples, so a VM found by the first sample shows
    // that it is being measured.
    let cpu_note = if cpu.is_none() && usage.memory.is_some() {
        format!("measuring… · of {cpus} vCPUs")
    } else {
        format!("of {cpus} vCPUs")
    };
    let memory = fraction(usage.memory, plan.memory_gib);
    let memory_note = join_notes(&[
        format_size(usage.memory, plan.memory_gib),
        "includes the guest's file cache".to_owned(),
    ]);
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

    vec![
        Meter::new("CPU".into(), cpu, "", cpu_note),
        Meter::new("Memory".into(), memory, "plain", memory_note),
        Meter::new("Disk image".into(), disk, level(disk), disk_note),
    ]
}

#[cfg(test)]
mod tests;
