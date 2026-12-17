//! Collect read-only evidence about a sandbox and its task.

use crate::runner::{LogEvent, Outcome};
use crate::sandbox::{self, ContainerInfo};
use rustix::fs::{Mode, OFlags, open, openat};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Write};
use std::num::NonZeroU64;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// Silence budget for long-running tools, based on both logs and progress.
const QUIET_SECONDS: u64 = 600;

/// A health report could not identify the sandbox or write the result.
#[derive(Debug, thiserror::Error)]
pub enum HealthError {
    /// The task's retained container could not be identified or inspected.
    #[error(transparent)]
    Sandbox(#[from] sandbox::SandboxError),
    /// The report could not be serialized or written.
    #[error("cannot write sandbox health report: {0}")]
    Output(#[from] io::Error),
}

/// One health snapshot used for both human-readable and JSON output.
#[derive(Serialize)]
struct HealthReport {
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

/// Resource values from one Docker stats sample, with Docker's units intact.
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

/// A diagnostic with a stable JSON kind, evidence and a next action.
#[derive(Serialize)]
struct Finding {
    kind: &'static str,
    detail: String,
    next: &'static str,
}

/// Recent event evidence and whether either stream has output this invocation.
#[derive(Default)]
struct RecentLogs {
    evidence: Evidence,
    last_agent_output_at: Option<String>,
    has_output: bool,
}

/// Run phase, retry deadline and last known problem derived from log events.
#[derive(Default)]
pub struct Evidence {
    phase: Option<String>,
    until: Option<u64>,
    last_problem: Option<Problem>,
}

/// Actionable outcomes shared by the dashboard and health report.
#[derive(Clone, Copy)]
enum Problem {
    Login,
    Quota,
    Timeout,
    Failed,
    Stalled,
}

/// Inspect the task's retained run and write its current health report.
///
/// # Errors
///
/// Returns an error if the sandbox cannot be identified or the report cannot be
/// written.
///
/// # Panics
///
/// Panics if the provider reset timestamp expression is invalid.
pub fn health(task_dir: &Path, json: bool, writer: impl Write) -> Result<(), HealthError> {
    let report = HealthReport::collect(task_dir, ContainerInfo::inspect_task(task_dir)?);
    Ok(report.write(json, writer)?)
}

impl HealthReport {
    /// Collect available evidence and record failed probes as findings.
    ///
    /// # Panics
    ///
    /// Panics if the provider reset timestamp expression is invalid.
    fn collect(task_dir: &Path, info: ContainerInfo) -> Self {
        let log_probe = RecentLogs::from_container_logs(&info);
        let mut report = Self {
            container_id: info.id,
            phase: info.state.phase().to_owned(),
            state: info.state,
            resources: None,
            last_agent_output_at: None,
            progress_modified_unix_seconds: None,
            retry_at_unix_seconds: None,
            blockers: None,
            findings: Vec::new(),
        };
        if report
            .state
            .error
            .as_deref()
            .is_some_and(|error| !error.is_empty())
        {
            report.findings.push(Finding {
                kind: "docker-error",
                detail: "Docker recorded a container error in its state".into(),
                next: "Read the Docker error in the health report.",
            });
        }

        let recent_logs = log_probe
            .map_err(|error| report.unavailable("Container logs", &error))
            .ok();
        report.record_task_files(task_dir);

        let current_time = unix_time_seconds();
        if report.state.is_running() {
            report.sample_resources();
            report.check_silence(current_time, recent_logs.as_ref());
        }
        if report.state.oom_killed || report.saw_oom(current_time) {
            report.findings.push(Finding {
                kind: "out-of-memory",
                detail: "Docker recorded an OOM kill for this container".into(),
                next: "Review memory limits and the last tool activity in the logs.",
            });
        }
        report.record_outcome(recent_logs);
        report
    }

    /// Write the report in the requested format.
    ///
    /// # Errors
    ///
    /// Returns an error if the report cannot be serialized or written.
    fn write(&self, json: bool, mut writer: impl Write) -> io::Result<()> {
        if json {
            serde_json::to_writer_pretty(&mut writer, self).map_err(io::Error::other)?;
            writeln!(writer)?;
            return Ok(());
        }
        writeln!(writer, "{} (container {})", self.phase, self.container_id)?;
        if let Some(error) = self
            .state
            .error
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            let error: String = error.chars().filter(|ch| !ch.is_control()).collect();
            writeln!(writer, "Docker error {error}")?;
        }
        if let Some(sample) = &self.resources {
            writeln!(
                writer,
                "CPU {} · memory {} · processes/threads {}",
                sample.cpu_percent, sample.memory_usage, sample.pids
            )?;
        }
        if let Some(at) = &self.last_agent_output_at {
            writeln!(writer, "Last agent output {at}")?;
        }
        let current_time = unix_time_seconds();
        if let Some(at) = self.progress_modified_unix_seconds {
            writeln!(
                writer,
                "Progress updated {}s ago",
                current_time.saturating_sub(at)
            )?;
        }
        if let Some(delay) = self
            .retry_at_unix_seconds
            .and_then(|at| NonZeroU64::new(at.saturating_sub(current_time)))
        {
            writeln!(writer, "Retry in {delay}s")?;
        }
        if self.findings.is_empty() {
            writeln!(writer, "No issues found in the available evidence.")?;
        }
        for finding in &self.findings {
            writeln!(
                writer,
                "{} — {}. {}",
                finding.kind, finding.detail, finding.next
            )?;
        }
        if let Some(blockers) = &self.blockers {
            writeln!(writer, "\n{blockers}")?;
        }
        Ok(())
    }

    /// Check the task's blocker note and use progress file mtime as activity.
    fn record_task_files(&mut self, task_dir: &Path) {
        self.blockers = read_blocker_note(task_dir)
            .map_err(|error| self.unavailable("Blocker note", &error))
            .ok()
            .flatten();
        if self.blockers.is_some() {
            self.findings.push(Finding {
                kind: "task-blocker",
                detail: "The task recorded a blocker in out/BLOCKERS.md".into(),
                next: "Read the active blocker note below.",
            });
        }
        self.progress_modified_unix_seconds = open_task_file(task_dir, "PROGRESS.md")
            .and_then(|file| file.map(|file| file.metadata()?.modified()).transpose())
            .map_err(|error| self.unavailable("Progress timestamp", &error))
            .ok()
            .flatten()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| time.as_secs());
    }

    /// Capture current resource use and flag memory near its limit.
    fn sample_resources(&mut self) {
        // Flag pressure before the configured memory limit is reached.
        const PRESSURE_PERCENT: f64 = 90.0;
        self.resources = read_docker_stdout(&[
            "stats",
            "--no-stream",
            "--format",
            "json",
            &self.container_id,
        ])
        .and_then(|text| serde_json::from_str::<Resources>(&text).map_err(io::Error::other))
        .map_err(|error| self.unavailable("Resource sample", &error))
        .ok();
        if let Some(sample) = &self.resources
            && sample
                .memory_percent
                .trim_end_matches('%')
                .parse::<f64>()
                .is_ok_and(|percent| percent >= PRESSURE_PERCENT)
        {
            self.findings.push(Finding {
                kind: "memory-pressure",
                detail: format!(
                    "Memory is at {} ({})",
                    sample.memory_percent, sample.memory_usage
                ),
                next: "Check the memory limit and the most recent tool activity.",
            });
        }
    }

    /// Look for an idle period after prior output, excluding waits and recent
    /// progress.
    fn check_silence(&mut self, current_time: u64, recent_logs: Option<&RecentLogs>) {
        let Some(recent_logs) = recent_logs else {
            return;
        };
        if recent_logs.evidence.is_waiting(current_time)
            || self
                .progress_modified_unix_seconds
                .is_some_and(|at| current_time.saturating_sub(at) < QUIET_SECONDS)
        {
            return;
        }
        if !recent_logs.has_output {
            self.findings.push(Finding {
                kind: "activity-unavailable",
                detail: "The sandbox is running without retained agent output or recent progress"
                    .into(),
                next: "Check whether the agent has started or a tool is working silently.",
            });
            return;
        }
        // Any recent output counts, including stderr and non-JSON lines.
        let since = current_time.saturating_sub(QUIET_SECONDS).to_string();
        match sandbox::probe_docker(&["logs", "--since", &since, "--tail", "1", &self.container_id])
        {
            Ok(result) if !result.status.success() => self.unavailable(
                "Recent activity check",
                &io::Error::other("Docker logs unavailable"),
            ),
            Ok(result) if result.stdout.is_empty() && result.stderr.is_empty() => {
                self.findings.push(Finding {
                    kind: "possible-stall",
                    detail: format!(
                        "No container output or progress updates for {QUIET_SECONDS} seconds"
                    ),
                    next: "Check whether a long-running tool is still making progress.",
                });
            }
            Ok(_) => {}
            Err(error) => self.unavailable("Recent activity check", &error),
        }
    }

    /// Look for a Docker OOM event since the current container start.
    fn saw_oom(&mut self, now: u64) -> bool {
        let Some(start) = self.state.started_at.as_deref() else {
            return false;
        };
        let until = now.to_string();
        let filter = format!("container={}", self.container_id);
        match read_docker_stdout(&[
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
                self.unavailable("Docker OOM event history", &error);
                false
            }
        }
    }

    /// Prefer the log outcome and fall back to exit codes for login and quota.
    fn record_outcome(&mut self, recent_logs: Option<RecentLogs>) {
        let problem = recent_logs
            .as_ref()
            .and_then(|logs| logs.evidence.last_problem)
            .or(match self.phase.as_str() {
                "login-required" => Some(Problem::Login),
                "limited" => Some(Problem::Quota),
                _ => None,
            });
        if let Some(problem) = problem {
            self.findings.push(problem.finding());
        }
        if matches!(self.phase.as_str(), "failed" | "incomplete" | "interrupted") {
            self.findings.push(Finding {
                kind: "unfinished",
                detail: format!("The sandbox exited with task state {}", self.phase),
                next: "Review agentbox logs and resume the task if appropriate.",
            });
        }
        if let Some(recent_logs) = recent_logs {
            self.retry_at_unix_seconds = recent_logs.evidence.until;
            self.last_agent_output_at = recent_logs.last_agent_output_at;
        }
    }

    /// Preserve a probe failure so missing evidence is visible in the report.
    fn unavailable(&mut self, source: &str, error: &io::Error) {
        self.findings.push(Finding {
            kind: "evidence-unavailable",
            detail: format!("{source} unavailable ({error})"),
            next: "Review Docker output and access to the task directory.",
        });
    }
}

impl RecentLogs {
    /// Read a bounded log tail, scoped to the current start time if available.
    ///
    /// # Errors
    ///
    /// Returns an error if Docker cannot retrieve the logs.
    ///
    /// # Panics
    ///
    /// Panics if the provider reset timestamp expression is invalid.
    fn from_container_logs(info: &ContainerInfo) -> io::Result<Self> {
        // Retain enough events for context without reading the full transcript.
        const LOG_LINES: &str = "200";
        let mut args = vec!["logs", "--timestamps", "--tail", LOG_LINES];
        if let Some(start) = info.state.started_at.as_deref() {
            args.extend(["--since", start]);
        }
        args.push(&info.id);
        let result = sandbox::probe_docker(&args)?;
        if !result.status.success() {
            return Err(io::Error::other("Docker logs unavailable"));
        }
        let mut recent = Self {
            has_output: !result.stderr.is_empty(),
            ..Self::default()
        };
        for line in result.stdout.split(|byte| *byte == b'\n') {
            let Ok(line) = std::str::from_utf8(line) else {
                continue;
            };
            let Some((timestamp, text)) = line.split_once(' ') else {
                continue;
            };
            recent.has_output = true;
            let Some(log_event) = LogEvent::parse(text.as_bytes()) else {
                continue;
            };
            // Only provider events update the provider activity timestamp.
            if log_event.is_provider_event() {
                recent.last_agent_output_at = Some(timestamp.into());
            }
            recent.evidence.record_log_event(&log_event);
        }
        Ok(recent)
    }
}

impl Evidence {
    /// Fold a supervisor or provider event into the current run evidence.
    ///
    /// # Panics
    ///
    /// Panics if the provider reset timestamp expression is invalid.
    pub fn record_log_event(&mut self, log_event: &LogEvent) {
        if let Some(phase) = log_event.supervisor_phase() {
            self.phase = Some(phase.into());
            self.until = log_event.until;
            self.last_problem = match phase {
                "login_required" => Some(Problem::Login),
                "limited" | "waiting_for_limit" => Some(Problem::Quota),
                "turn_timeout" => Some(Problem::Timeout),
                "turn_failed" => Some(Problem::Failed),
                "stalled" => Some(Problem::Stalled),
                "done" => None,
                _ => self.last_problem,
            };
            return;
        }
        // Keep login and quota evidence across generic provider failures.
        self.last_problem = match log_event.turn_outcome(unix_time_seconds()) {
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
            Some(Outcome::Success) => None,
            _ => self.last_problem,
        };
    }

    /// Describe the latest known problem for display on the dashboard.
    pub fn last_problem(&self) -> Option<String> {
        self.last_problem.map(|problem| problem.finding().detail)
    }

    /// Detect a scheduled wait that should suppress the stall check.
    fn is_waiting(&self, now: u64) -> bool {
        self.until.is_some_and(|until| until > now)
            && matches!(
                self.phase.as_deref(),
                Some("waiting_for_limit" | "retry" | "stalled" | "continuing")
            )
    }
}

impl Problem {
    /// Map a provider or supervisor outcome to a user-facing diagnostic.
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

/// Read a limited snapshot of the agent's active blocker note.
///
/// # Errors
///
/// Returns an error if the note exists and cannot be safely read.
fn read_blocker_note(task_dir: &Path) -> io::Result<Option<String>> {
    // Bound the preview and use one extra byte to detect truncation.
    const MAX_NOTE_BYTES: usize = 16_384;
    let Some(file) = open_task_file(task_dir, "BLOCKERS.md")? else {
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

/// Open a task artifact for diagnostics without following sandbox symlinks.
///
/// # Errors
///
/// Returns an error for symlinks, special files or other inaccessible paths.
fn open_task_file(task_dir: &Path, name: &str) -> io::Result<Option<File>> {
    let output_dir = match open(
        task_dir.join("out"),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(output_dir) => output_dir,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    // Anchor the lookup to the opened directory and avoid blocking on a FIFO
    // before the file type check.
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

/// Read the output of a bounded Docker probe.
///
/// # Errors
///
/// Returns an error if Docker fails or reports non-UTF-8 output.
fn read_docker_stdout(args: &[&str]) -> io::Result<String> {
    let result = sandbox::probe_docker(args)?;
    if !result.status.success() {
        return Err(io::Error::other("Docker returned an error"));
    }
    String::from_utf8(result.stdout).map_err(io::Error::other)
}

/// Return the current Unix time in seconds for log and quota comparisons.
fn unix_time_seconds() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_silence_checks_progress_at_quiet_cutoff() {
        let current_time = QUIET_SECONDS * 2;
        let mut report = HealthReport {
            container_id: "run-id".into(),
            phase: "running".into(),
            state: serde_json::from_str(r#"{"Status":"running"}"#).unwrap(),
            resources: None,
            last_agent_output_at: None,
            progress_modified_unix_seconds: Some(current_time - QUIET_SECONDS),
            retry_at_unix_seconds: None,
            blockers: None,
            findings: Vec::new(),
        };

        report.check_silence(current_time, Some(&RecentLogs::default()));

        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, "activity-unavailable");
    }

    #[test]
    fn record_log_event_supervisor_problems() {
        for (phase, expected) in [
            (r#"{"agentbox":"login_required"}"#, "login-required"),
            (r#"{"agentbox":"waiting_for_limit"}"#, "quota"),
            (r#"{"agentbox":"limited"}"#, "quota"),
            (r#"{"agentbox":"turn_failed"}"#, "turn-failed"),
        ] {
            let mut evidence = Evidence::default();
            evidence.record_log_event(&serde_json::from_str(phase).unwrap());
            assert_eq!(
                evidence.last_problem.unwrap().finding().kind,
                expected,
                "{phase}"
            );
        }
    }

    #[test]
    fn record_log_event_provider_login() {
        let mut evidence = Evidence::default();
        evidence.record_log_event(
            &serde_json::from_str(r#"{"type":"turn.failed","error":{"code":"invalid_api_key"}}"#)
                .unwrap(),
        );
        assert_eq!(
            evidence.last_problem.unwrap().finding().kind,
            "login-required"
        );
    }

    #[test]
    fn record_log_event_provider_quota() {
        let mut evidence = Evidence::default();
        evidence.record_log_event(&serde_json::from_str(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":4000000000}}"#).unwrap());
        assert_eq!(evidence.last_problem.unwrap().finding().kind, "quota");
        assert!(evidence.until.unwrap() > unix_time_seconds());
    }

    #[test]
    fn record_log_event_provider_failure() {
        let mut evidence = Evidence::default();
        evidence.record_log_event(
            &serde_json::from_str(r#"{"type":"turn.failed","error":{"message":"build failed"}}"#)
                .unwrap(),
        );
        assert_eq!(evidence.last_problem.unwrap().finding().kind, "turn-failed");
    }

    #[test]
    fn record_log_event_generic_failure_preserves_login_reason() {
        let mut evidence = Evidence::default();
        evidence.record_log_event(
            &serde_json::from_str(r#"{"type":"turn.failed","error":{"code":"invalid_api_key"}}"#)
                .unwrap(),
        );
        evidence.record_log_event(
            &serde_json::from_str(r#"{"type":"turn.failed","error":{"message":"build failed"}}"#)
                .unwrap(),
        );
        assert_eq!(
            evidence.last_problem.unwrap().finding().kind,
            "login-required"
        );
    }

    #[test]
    fn record_log_event_success_clears_problem() {
        for success in [r#"{"agentbox":"done"}"#, r#"{"type":"turn.completed"}"#] {
            let mut evidence = Evidence::default();
            evidence
                .record_log_event(&serde_json::from_str(r#"{"agentbox":"turn_timeout"}"#).unwrap());
            evidence.record_log_event(&serde_json::from_str(success).unwrap());
            assert!(evidence.last_problem().is_none(), "{success}");
        }
    }

    #[test]
    fn is_waiting_ends_at_deadline() {
        let mut evidence = Evidence::default();
        evidence
            .record_log_event(&serde_json::from_str(r#"{"agentbox":"retry","until":60}"#).unwrap());
        assert!(evidence.is_waiting(59));
        assert!(!evidence.is_waiting(60));
    }

    #[test]
    fn is_waiting_requires_a_waiting_phase() {
        let mut evidence = Evidence::default();
        evidence.record_log_event(
            &serde_json::from_str(r#"{"agentbox":"running","until":60}"#).unwrap(),
        );
        assert!(!evidence.is_waiting(59));
    }

    #[test]
    fn read_blocker_note_keeps_note_at_limit() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let expected = "x".repeat(16_384);
        std::fs::write(out.join("BLOCKERS.md"), &expected).unwrap();
        assert_eq!(read_blocker_note(root.path()).unwrap().unwrap(), expected);
    }

    #[test]
    fn read_blocker_note_truncates_oversized_note() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("BLOCKERS.md"), "x".repeat(16_385)).unwrap();
        let note = read_blocker_note(root.path()).unwrap().unwrap();
        assert_eq!(
            note,
            format!("{}\n[Blocker note truncated]", "x".repeat(16_384))
        );
    }

    #[test]
    fn open_task_file_sets_close_on_exec() {
        let task = tempfile::tempdir().unwrap();
        let out = task.path().join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("BLOCKERS.md"), "blocked").unwrap();
        let file = open_task_file(task.path(), "BLOCKERS.md").unwrap().unwrap();
        let flags = rustix::io::fcntl_getfd(&file).unwrap();
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
    }

    #[test]
    fn open_task_file_rejects_fifo_without_a_writer() {
        let task = tempfile::tempdir().unwrap();
        let out = task.path().join("out");
        std::fs::create_dir(&out).unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, out.join("BLOCKERS.md"), Mode::RUSR).unwrap();
        let error = open_task_file(task.path(), "BLOCKERS.md").unwrap_err();
        assert_eq!(error.to_string(), "expected a regular file");
    }

    #[test]
    fn open_task_file_rejects_fifo_in_place_of_output_directory() {
        let task = tempfile::tempdir().unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, task.path().join("out"), Mode::RUSR).unwrap();
        let error = open_task_file(task.path(), "BLOCKERS.md").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
    }
}
