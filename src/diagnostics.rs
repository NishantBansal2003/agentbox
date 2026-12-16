//! Collect read-only evidence about a sandbox and its task.

use crate::runner::{self, Outcome};
use crate::sandbox::{self, ContainerInfo};
use rustix::fs::{Mode, OFlags, open, openat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::UNIX_EPOCH;

// Allow ten minutes for quiet tools before flagging a possible stall.
const QUIET_SECONDS: u64 = 600;

/// Latest diagnostic events observed for a sandbox.
#[derive(Default)]
pub struct Evidence {
    phase: Option<String>,
    until: Option<u64>,
    last_problem: Option<Problem>,
}

#[derive(Clone, Copy)]
enum Problem {
    Login,
    Quota,
    Timeout,
    Failed,
    Stalled,
}

impl Problem {
    fn finding(self) -> Finding {
        let (kind, detail, next) = match self {
            Self::Login => (
                "login-required",
                "Provider authentication failed",
                "Run agentbox login and resume the task.",
            ),
            Self::Quota => (
                "quota",
                "The provider reported a quota limit",
                "Check the reset time before resuming.",
            ),
            Self::Timeout => (
                "turn-timeout",
                "The agent turn exceeded its wall-clock limit",
                "Check the logs for the last tool call.",
            ),
            Self::Failed => (
                "turn-failed",
                "The agent reported a failed turn",
                "Check agentbox logs for the failure details.",
            ),
            Self::Stalled => (
                "repeated-stall",
                "The supervisor saw repeated short turns without progress",
                "Review the progress and blocker notes.",
            ),
        };
        Finding {
            kind,
            detail: detail.into(),
            next,
        }
    }
}

impl Evidence {
    /// Record the latest known problem from a supervisor or provider event.
    pub fn observe(&mut self, event: &Value) {
        if let Some(phase) = event["agentbox"].as_str() {
            self.phase = Some(phase.into());
            self.until = event["until"].as_u64();
            let problem = match phase {
                "login_required" => Some(Problem::Login),
                "limited" | "waiting_for_limit" => Some(Problem::Quota),
                "turn_timeout" => Some(Problem::Timeout),
                "turn_failed" => Some(Problem::Failed),
                "stalled" => Some(Problem::Stalled),
                "done" => {
                    self.last_problem = None;
                    return;
                }
                _ => None,
            };
            if problem.is_some() {
                self.last_problem = problem;
            }
            return;
        }
        let problem = match runner::decision(event, now()) {
            Some(Outcome::Login) => Some(Problem::Login),
            Some(Outcome::Limited(until)) => {
                self.until = Some(until);
                Some(Problem::Quota)
            }
            Some(Outcome::Failed)
                if !matches!(self.last_problem, Some(Problem::Login | Problem::Quota)) =>
            {
                Some(Problem::Failed)
            }
            Some(Outcome::Success) => {
                self.last_problem = None;
                return;
            }
            _ => None,
        };
        if problem.is_some() {
            self.last_problem = problem;
        }
    }

    /// Describe the latest known problem for display on the dashboard.
    pub fn last_problem(&self) -> Option<String> {
        self.last_problem.map(|problem| problem.finding().detail)
    }

    fn waiting(&self, now: u64) -> bool {
        self.until.is_some_and(|until| until > now)
            && matches!(
                self.phase.as_deref(),
                Some("waiting_for_limit" | "retry" | "stalled" | "continuing")
            )
    }
}

/// A health report could not identify the sandbox or write the result.
#[derive(Debug, thiserror::Error)]
pub enum HealthError {
    #[error(transparent)]
    Sandbox(#[from] sandbox::SandboxError),
    #[error("cannot write sandbox health report: {0}")]
    Output(#[from] io::Error),
}

#[derive(Serialize)]
struct Finding {
    kind: &'static str,
    detail: String,
    next: &'static str,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all(deserialize = "PascalCase"))]
struct Resources {
    #[serde(rename(deserialize = "CPUPerc"))]
    cpu_percent: String,
    #[serde(rename(deserialize = "MemPerc"))]
    memory_percent: String,
    #[serde(rename(deserialize = "MemUsage"))]
    memory_usage: String,
    #[serde(rename(deserialize = "PIDs"))]
    pids: String,
}

#[derive(Default)]
struct Recent {
    evidence: Evidence,
    last_agent_output_at: Option<String>,
    has_output: bool,
}

#[derive(Serialize)]
struct Report {
    container_id: String,
    phase: String,
    state: sandbox::ContainerState,
    resources: Option<Resources>,
    last_agent_output_at: Option<String>,
    progress_modified_unix_seconds: Option<u64>,
    retry_at_unix_seconds: Option<u64>,
    blockers: Option<String>,
    findings: Vec<Finding>,
}

fn now() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_secs()
}

/// Read the output of a bounded Docker probe.
///
/// # Errors
///
/// Returns an error if Docker fails or reports non-UTF-8 output.
fn output(args: &[&str]) -> io::Result<String> {
    let result = sandbox::probe(args)?;
    if !result.status.success() {
        return Err(io::Error::other("Docker returned an error"));
    }
    String::from_utf8(result.stdout).map_err(io::Error::other)
}

/// Read timestamped logs from the full current container invocation.
///
/// # Errors
///
/// Returns an error if Docker cannot retrieve the logs.
fn recent(info: &ContainerInfo) -> io::Result<Recent> {
    const LOG_LINES: &str = "200";
    let mut args = vec!["logs", "--timestamps", "--tail", LOG_LINES];
    if let Some(start) = info.state.started_at.as_deref() {
        args.extend(["--since", start]);
    }
    args.push(&info.id);
    let result = sandbox::probe(&args)?;
    if !result.status.success() {
        return Err(io::Error::other("Docker logs unavailable"));
    }
    let mut recent = Recent {
        has_output: !result.stderr.is_empty(),
        ..Recent::default()
    };
    for line in result.stdout.split(|byte| *byte == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        let Some((timestamp, text)) = line.split_once(' ') else {
            continue;
        };
        recent.has_output = true;
        if let Ok(event) = serde_json::from_str::<Value>(text) {
            if event["agentbox"].is_null() && event["type"].is_string() {
                recent.last_agent_output_at = Some(timestamp.into());
            }
            recent.evidence.observe(&event);
        }
    }
    Ok(recent)
}

/// Open an optional regular file beneath the output directory.
///
/// # Errors
///
/// Returns an error for symlinks, special files or other inaccessible paths.
fn task_file(task_dir: &Path, name: &str) -> io::Result<Option<File>> {
    let output_dir = match open(
        task_dir.join("out"),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(output_dir) => output_dir,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let file = match openat(
        output_dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    Ok(Some(file))
}

/// Read a limited snapshot of the agent's active blocker note.
///
/// # Errors
///
/// Returns an error if the note exists and cannot be safely read.
fn blockers(task_dir: &Path) -> io::Result<Option<String>> {
    const MAX_NOTE_BYTES: usize = 16_384;
    let Some(file) = task_file(task_dir, "BLOCKERS.md")? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take((MAX_NOTE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > MAX_NOTE_BYTES;
    bytes.truncate(MAX_NOTE_BYTES);
    let mut text: String = String::from_utf8_lossy(&bytes)
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    if truncated {
        text.push_str("\n[Blocker note truncated]");
    }
    Ok((!text.is_empty()).then_some(text))
}

fn unavailable(findings: &mut Vec<Finding>, source: &str, error: &io::Error) {
    findings.push(Finding {
        kind: "evidence-unavailable",
        detail: format!("{source} unavailable ({error})"),
        next: "Review Docker output and access to the task directory.",
    });
}

fn report(task_dir: &Path, info: ContainerInfo) -> Report {
    let mut findings = Vec::new();
    if info
        .state
        .error
        .as_deref()
        .is_some_and(|error| !error.is_empty())
    {
        findings.push(Finding {
            kind: "docker-error",
            detail: "Docker recorded a container error in its state".into(),
            next: "Read the Docker error in the health report.",
        });
    }
    let log = match recent(&info) {
        Ok(log) => Some(log),
        Err(error) => {
            unavailable(&mut findings, "Container logs", &error);
            None
        }
    };
    let blockers = blockers(task_dir).unwrap_or_else(|error| {
        unavailable(&mut findings, "Blocker note", &error);
        None
    });
    if blockers.is_some() {
        findings.push(Finding {
            kind: "task-blocker",
            detail: "The task recorded a blocker in out/BLOCKERS.md".into(),
            next: "Read the active blocker note below.",
        });
    }
    let progress = task_file(task_dir, "PROGRESS.md")
        .and_then(|file| file.map(|file| file.metadata()?.modified()).transpose())
        .unwrap_or_else(|error| {
            unavailable(&mut findings, "Progress timestamp", &error);
            None
        })
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|time| time.as_secs());
    let mut resources = None;
    let current_time = now();
    let running = info.state.status == "running";
    if running {
        resources = sample_resources(&info.id, &mut findings);
        let expected_wait = log
            .as_ref()
            .is_some_and(|log| log.evidence.waiting(current_time));
        if !expected_wait
            && progress.is_none_or(|at| current_time.saturating_sub(at) >= QUIET_SECONDS)
        {
            check_silence(&info.id, current_time, log.as_ref(), &mut findings);
        }
    }
    if info.state.oom_killed || saw_oom(&info, current_time, &mut findings) {
        findings.push(Finding {
            kind: "out-of-memory",
            detail: "Docker recorded an OOM kill for this container".into(),
            next: "Review memory limits and the last tool activity in the logs.",
        });
    }
    let phase = info.state.phase().to_owned();
    let problem = log
        .as_ref()
        .and_then(|log| log.evidence.last_problem)
        .or(match phase.as_str() {
            "login-required" => Some(Problem::Login),
            "limited" => Some(Problem::Quota),
            _ => None,
        });
    if let Some(problem) = problem {
        findings.push(problem.finding());
    }
    if matches!(phase.as_str(), "failed" | "incomplete" | "interrupted") {
        findings.push(Finding {
            kind: "unfinished",
            detail: format!("The sandbox exited with task state {phase}"),
            next: "Review agentbox logs and resume the task if appropriate.",
        });
    }
    Report {
        container_id: info.id,
        phase,
        state: info.state,
        resources,
        retry_at_unix_seconds: log.as_ref().and_then(|log| log.evidence.until),
        last_agent_output_at: log.and_then(|log| log.last_agent_output_at),
        progress_modified_unix_seconds: progress,
        blockers,
        findings,
    }
}

fn sample_resources(id: &str, findings: &mut Vec<Finding>) -> Option<Resources> {
    const PRESSURE_PERCENT: f64 = 90.0;
    let resources = output(&["stats", "--no-stream", "--format", "json", id])
        .and_then(|text| serde_json::from_str::<Resources>(&text).map_err(io::Error::other))
        .map_err(|error| unavailable(findings, "Resource sample", &error))
        .ok();
    if let Some(sample) = &resources
        && sample
            .memory_percent
            .trim_end_matches('%')
            .parse::<f64>()
            .is_ok_and(|percent| percent >= PRESSURE_PERCENT)
    {
        findings.push(Finding {
            kind: "memory-pressure",
            detail: format!(
                "Memory is at {} ({})",
                sample.memory_percent, sample.memory_usage
            ),
            next: "Check the memory limit and the most recent tool activity.",
        });
    }
    resources
}

fn check_silence(id: &str, current_time: u64, log: Option<&Recent>, findings: &mut Vec<Finding>) {
    let Some(log) = log else {
        return;
    };
    if !log.has_output {
        findings.push(Finding {
            kind: "activity-unavailable",
            detail: "The sandbox is running without retained agent output or recent progress"
                .into(),
            next: "Check whether the agent has started or a tool is working silently.",
        });
        return;
    }
    let since = current_time.saturating_sub(QUIET_SECONDS).to_string();
    match sandbox::probe(&["logs", "--since", &since, "--tail", "1", id]) {
        Ok(result) if result.status.success() => {
            if result.stdout.is_empty() && result.stderr.is_empty() {
                findings.push(Finding {
                    kind: "possible-stall",
                    detail: format!(
                        "No container output or progress updates for {QUIET_SECONDS} seconds"
                    ),
                    next: "Check whether a long-running tool is still making progress.",
                });
            }
        }
        Ok(_) => unavailable(
            findings,
            "Recent activity check",
            &io::Error::other("Docker logs unavailable"),
        ),
        Err(error) => unavailable(findings, "Recent activity check", &error),
    }
}

fn saw_oom(info: &ContainerInfo, now: u64, findings: &mut Vec<Finding>) -> bool {
    let Some(start) = info.state.started_at.as_deref() else {
        return false;
    };
    let until = now.to_string();
    let filter = format!("container={}", info.id);
    match output(&[
        "events",
        "--since",
        start,
        "--until",
        &until,
        "--filter",
        &filter,
        "--filter",
        "event=oom",
        "--format",
        "{{.Action}}",
    ]) {
        Ok(events) => events.lines().any(|line| line == "oom"),
        Err(error) => {
            unavailable(findings, "Docker OOM event history", &error);
            false
        }
    }
}

/// Print the current health report for a task.
///
/// # Errors
///
/// Returns an error if the sandbox cannot be identified or the report cannot be written.
pub fn health(task_dir: &Path, json: bool, mut writer: impl Write) -> Result<(), HealthError> {
    let name = sandbox::run_name(task_dir)?;
    let report = report(task_dir, sandbox::inspect(&name, &name)?);
    if json {
        serde_json::to_writer_pretty(&mut writer, &report).map_err(io::Error::other)?;
        writeln!(writer)?;
        return Ok(());
    }
    writeln!(
        writer,
        "{} (container {})",
        report.phase, report.container_id
    )?;
    if let Some(error) = report
        .state
        .error
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        let error: String = error.chars().filter(|ch| !ch.is_control()).collect();
        writeln!(writer, "Docker error {error}")?;
    }
    if let Some(sample) = &report.resources {
        writeln!(
            writer,
            "CPU {} · memory {} · processes/threads {}",
            sample.cpu_percent, sample.memory_usage, sample.pids
        )?;
    }
    if let Some(at) = &report.last_agent_output_at {
        writeln!(writer, "Last agent output {at}")?;
    }
    if let Some(at) = report.progress_modified_unix_seconds {
        writeln!(writer, "Progress updated {}s ago", now().saturating_sub(at))?;
    }
    if let Some(at) = report.retry_at_unix_seconds.filter(|at| *at > now()) {
        writeln!(writer, "Retry in {}s", at.saturating_sub(now()))?;
    }
    if report.findings.is_empty() {
        writeln!(writer, "No issues found in the available evidence.")?;
    }
    for finding in &report.findings {
        writeln!(
            writer,
            "{} — {}. {}",
            finding.kind, finding.detail, finding.next
        )?;
    }
    if let Some(blockers) = &report.blockers {
        writeln!(writer, "\n{blockers}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn waiting_ends_at_deadline() {
        let mut evidence = Evidence::default();
        evidence.observe(&json!({"agentbox":"retry","until":60}));
        assert!(evidence.waiting(59));
        assert!(!evidence.waiting(60));
    }

    #[test]
    fn waiting_requires_a_waiting_phase() {
        let mut evidence = Evidence::default();
        evidence.observe(&json!({"agentbox":"running","until":60}));
        assert!(!evidence.waiting(59));
    }

    #[test]
    fn observe_supervisor_problems() {
        for (phase, expected) in [
            ("login_required", "login-required"),
            ("waiting_for_limit", "quota"),
            ("limited", "quota"),
            ("turn_failed", "turn-failed"),
        ] {
            let mut evidence = Evidence::default();
            evidence.observe(&json!({"agentbox":phase}));
            assert_eq!(
                evidence.last_problem.unwrap().finding().kind,
                expected,
                "{phase}"
            );
        }
    }

    #[test]
    fn observe_provider_login() {
        let mut evidence = Evidence::default();
        evidence.observe(&json!({"type":"turn.failed","error":{"code":"invalid_api_key"}}));
        assert_eq!(
            evidence.last_problem.unwrap().finding().kind,
            "login-required"
        );
    }

    #[test]
    fn observe_provider_quota() {
        let mut evidence = Evidence::default();
        evidence.observe(&json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":4_000_000_000u64}}));
        assert_eq!(evidence.last_problem.unwrap().finding().kind, "quota");
        assert!(evidence.until.unwrap() > now());
    }

    #[test]
    fn observe_provider_failure() {
        let mut evidence = Evidence::default();
        evidence.observe(&json!({"type":"turn.failed","error":{"message":"build failed"}}));
        assert_eq!(evidence.last_problem.unwrap().finding().kind, "turn-failed");
    }

    #[test]
    fn observe_generic_failure_preserves_login_reason() {
        let mut evidence = Evidence::default();
        evidence.observe(&json!({"type":"turn.failed","error":{"code":"invalid_api_key"}}));
        evidence.observe(&json!({"type":"turn.failed","error":{"message":"build failed"}}));
        assert_eq!(
            evidence.last_problem.unwrap().finding().kind,
            "login-required"
        );
    }

    #[test]
    fn observe_success_clears_problem() {
        for success in [json!({"agentbox":"done"}), json!({"type":"turn.completed"})] {
            let mut evidence = Evidence::default();
            evidence.observe(&json!({"agentbox":"turn_timeout"}));
            evidence.observe(&success);
            assert!(evidence.last_problem().is_none(), "{success}");
        }
    }

    #[test]
    fn blockers_truncates_oversized_note() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("BLOCKERS.md"), "x".repeat(16_385)).unwrap();
        let note = blockers(root.path()).unwrap().unwrap();
        assert_eq!(
            note,
            format!("{}\n[Blocker note truncated]", "x".repeat(16_384))
        );
    }

    #[test]
    fn blockers_keeps_note_at_limit() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let expected = "x".repeat(16_384);
        std::fs::write(out.join("BLOCKERS.md"), &expected).unwrap();
        assert_eq!(blockers(root.path()).unwrap().unwrap(), expected);
    }
}
