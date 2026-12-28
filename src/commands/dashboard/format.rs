//! Format times, quantities and labels for the dashboard.

use super::summary::{Activity, LINE_CHARS, cut};
use crate::runner::events::SupervisorEvent;
use crate::runs::Phase;
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use std::path::Path;

/// Used fraction of a quota or disk image at which its bar turns amber.
const WARN_USE: f64 = 0.75;
/// Used fraction at which a bar turns red.
const FULL_USE: f64 = 0.9;
/// Bytes in one GiB, for memory and disk sizes.
const GIB: f64 = 1_073_741_824.0;

/// All timestamps on one page use the same instant and zone.
pub struct Clock {
    /// Unix seconds at the start of the refresh.
    pub now: u64,
    /// Local time zone selected at dashboard startup.
    pub zone: TimeZone,
}

impl Clock {
    /// Format `time`, in Unix seconds, as a time of day in `zone`, with seconds
    /// when `seconds` is set. A time on another day than `now` also shows its
    /// date. A time out of range shows nothing.
    pub fn time(&self, time: u64, seconds: bool) -> String {
        let (Some(time), Some(now)) = (zoned(time, &self.zone), zoned(self.now, &self.zone)) else {
            return String::new();
        };
        let clock = if seconds { "%-I:%M:%S %p" } else { "%-I:%M %p" };
        if time.date() == now.date() {
            return time.strftime(clock).to_string();
        }
        time.strftime(&format!("%b %-d, {clock}")).to_string()
    }

    /// Describe how long until `time`, in Unix seconds, from `now`.
    pub fn wait(&self, time: u64) -> String {
        match time.checked_sub(self.now).filter(|wait| *wait > 0) {
            Some(wait) => format!("in {}", format_duration(wait)),
            None => "now".into(),
        }
    }

    /// Describe how long ago `time`, in Unix seconds, was at `now`. A time
    /// after `now`, from clock skew, counts as now.
    pub fn age(&self, time: u64) -> String {
        format!("{} ago", format_duration(self.now.saturating_sub(time)))
    }
}

/// Return `time`, in Unix seconds, in `zone`, or `None` when it is out of
/// range.
fn zoned(time: u64, zone: &TimeZone) -> Option<ZonedDateTime> {
    let time = Timestamp::from_second(i64::try_from(time).ok()?).ok()?;
    Some(time.to_zoned_datetime(zone.clone()))
}

/// Describe a supervisor phase, provider event or tool name in words.
pub fn describe_activity(activity: &Activity) -> String {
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
pub fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Running => "Running",
        Phase::Done => "Done",
        Phase::Stopped => "Stopped",
        Phase::LoginRequired => "Sign-in required",
        Phase::Exited => "Exited",
    }
}

/// Name a provider quota window for people.
pub fn quota_name(window: &str) -> String {
    match window {
        "five_hour" => "5-hour limit".into(),
        "seven_day" => "Weekly limit".into(),
        other => other.replace('_', " "),
    }
}

/// Return the task directory's name, or its whole path when it has none.
pub fn task_name(task: &Path) -> String {
    task.file_name()
        .unwrap_or(task.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Split a command that starts with `cd <directory>` followed by `&&`, `;`
/// or a new line into the directory and the rest. A directory with spaces
/// or quotes is not split off.
pub fn split_cd(command: &str) -> Option<(&str, &str)> {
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
pub fn error_headline(error: &str) -> String {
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
pub fn first_line(text: &str) -> String {
    cut(text.trim().lines().next().unwrap_or_default(), LINE_CHARS)
}

/// Describe a size in bytes against a limit in GiB.
pub fn format_size(bytes: Option<u64>, limit: Option<u16>) -> String {
    let size = bytes.map_or_else(String::new, |bytes| format!("{:.1} GiB", gib(bytes)));
    let limit = limit.map_or_else(String::new, |limit| format!(" of {limit} GiB"));
    size + &limit
}

/// Describe a duration in seconds with its two largest units, rounded down.
pub fn format_duration(seconds: u64) -> String {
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
pub fn fraction(bytes: Option<u64>, limit: Option<u16>) -> Option<f64> {
    Some(gib(bytes?) / f64::from(limit?))
}

/// Join the non-empty notes with a separator.
pub fn join_notes(notes: &[String]) -> String {
    let notes: Vec<_> = notes
        .iter()
        .map(String::as_str)
        .filter(|note| !note.is_empty())
        .collect();
    notes.join(" · ")
}

/// Convert a used fraction to a percentage between 0 and 100.
pub fn percent(used: f64) -> f64 {
    (used * 100.0).clamp(0.0, 100.0)
}

/// Convert bytes to GiB.
pub fn gib(bytes: u64) -> f64 {
    // Precision loss starts above 2^53 bytes, far beyond any VM's size.
    #[allow(clippy::cast_precision_loss)]
    let bytes = bytes as f64;
    bytes / GIB
}

/// Split a line that starts with an RFC 3339 time and a space into the
/// time, in Unix seconds, and the rest.
pub fn split_time(line: &str) -> Option<(u64, &str)> {
    let (first, rest) = line.split_once(' ')?;
    let time: Timestamp = first.parse().ok()?;
    let rest = rest.trim_start();
    (!rest.is_empty()).then_some((u64::try_from(time.as_second()).ok()?, rest))
}

/// Name the bar colour of a quota or disk image: amber from [`WARN_USE`],
/// red from [`FULL_USE`], else the default.
pub fn level(used: Option<f64>) -> &'static str {
    match used {
        Some(used) if used >= FULL_USE => "full",
        Some(used) if used >= WARN_USE => "warn",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::WRITTEN;
    use super::*;
    #[test]
    fn split_time_needs_a_leading_rfc_3339_time_and_text() {
        for (line, expected) in [
            (
                "1970-01-01T01:00:00Z unit 01 done",
                Some((3600, "unit 01 done")),
            ),
            ("1970-01-01T06:30:00+05:30  done", Some((3600, "done"))),
            ("1970-01-01T01:00+00 done", Some((3600, "done"))),
            ("1970-01-01T01:00:00Z ", None),
            ("1970-01-01T01:00:00Z", None),
            ("1970-01-01 01:00:00Z done", None),
            ("unit 01 done", None),
            ("1969-12-31T23:59:59Z before", None),
        ] {
            assert_eq!(split_time(line), expected, "{line:?}");
        }
    }

    #[test]
    fn level_marks_warning_and_full_use() {
        for (used, expected) in [
            (None, ""),
            (Some(WARN_USE - 0.001), ""),
            (Some(WARN_USE), "warn"),
            (Some(FULL_USE - 0.001), "warn"),
            (Some(FULL_USE), "full"),
        ] {
            assert_eq!(level(used), expected, "{used:?}");
        }
    }

    #[test]
    fn time_shows_the_date_of_another_day() {
        let india = TimeZone::fixed(jiff::tz::offset(5));
        for (time, now, zone, seconds, expected) in [
            (WRITTEN, WRITTEN, &TimeZone::UTC, false, "11:19 AM"),
            (WRITTEN, WRITTEN, &TimeZone::UTC, true, "11:19:04 AM"),
            (
                WRITTEN,
                WRITTEN + 86_400,
                &TimeZone::UTC,
                false,
                "Dec 23, 11:19 AM",
            ),
            (WRITTEN, WRITTEN, &india, false, "4:19 PM"),
            (WRITTEN + 46_000, WRITTEN, &india, false, "Dec 24, 5:05 AM"),
            (u64::MAX, WRITTEN, &TimeZone::UTC, false, ""),
        ] {
            assert_eq!(
                Clock {
                    now,
                    zone: zone.clone()
                }
                .time(time, seconds),
                expected,
                "{time} at {now}"
            );
        }
    }

    #[test]
    fn describe_activity_names_phases_and_tools() {
        use crate::agent::Agent;
        use Activity::{Responding, SessionStarted, Starting, Supervisor, Tool, TurnEnded};
        use SupervisorEvent as Event;
        for (activity, expected) in [
            (Starting, "Starting a turn"),
            (
                Supervisor(Event::Running {
                    agent: Agent::Codex,
                    turn: 1,
                    turns: 2,
                }),
                "Starting a turn",
            ),
            (
                Supervisor(Event::Continuing { until: 10 }),
                "Starting a turn",
            ),
            (
                Supervisor(Event::WaitingForLimit { until: 10 }),
                "Waiting for the usage limit to reset",
            ),
            (
                Supervisor(Event::Retry { until: 10 }),
                "Waiting to retry after a failed turn",
            ),
            (
                Supervisor(Event::Stalled { until: 20 }),
                "Paused because recent turns made no progress",
            ),
            (Supervisor(Event::TurnFailed { turn: 1 }), "The turn failed"),
            (
                Supervisor(Event::TurnTimeout { turn: 1 }),
                "The turn reached its time limit",
            ),
            (
                Supervisor(Event::LoginRequired),
                "The agent's sign-in has expired",
            ),
            (Supervisor(Event::Done), "Finished"),
            (SessionStarted, "Starting the agent"),
            (TurnEnded, "The turn ended"),
            (Responding, "Thinking and writing"),
        ] {
            assert_eq!(describe_activity(&activity), expected, "{activity:?}");
        }
        for (tools, expected) in [
            ("reasoning agent_message", "Thinking and writing"),
            ("Bash command_execution", "Running a shell command"),
            ("Read", "Reading a file"),
            (
                "Edit MultiEdit Write NotebookEdit file_change",
                "Editing files",
            ),
            ("Grep Glob", "Searching files"),
            ("Agent Task", "Starting a subagent"),
            ("WebFetch WebSearch web_search", "Searching the web"),
            ("TodoWrite todo_list", "Updating its plan"),
            ("working", "Working"),
            ("Skill", "Using Skill"),
        ] {
            for tool in tools.split_whitespace() {
                assert_eq!(describe_activity(&Tool(tool.into())), expected, "{tool}");
            }
        }
    }

    #[test]
    fn quota_name_reads_known_windows() {
        for (window, expected) in [
            ("five_hour", "5-hour limit"),
            ("seven_day", "Weekly limit"),
            ("seven_day_opus", "seven day opus"),
        ] {
            assert_eq!(quota_name(window), expected, "{window}");
        }
    }

    #[test]
    fn task_name_uses_the_directory_name() {
        for (task, expected) in [("/a/run", "run"), ("/", "/"), ("run", "run")] {
            assert_eq!(task_name(Path::new(task)), expected, "{task}");
        }
    }

    #[test]
    fn split_cd_needs_a_plain_directory_and_a_command() {
        for (command, expected) in [
            ("cd /w && make", Some(("/w", "make"))),
            ("  cd /w; make", Some(("/w", "make"))),
            ("cd /w ;make", Some(("/w", "make"))),
            ("cd /w\nmake", Some(("/w", "make"))),
            ("cd /w", None),
            ("cd /w && ", None),
            ("cd /w || make", None),
            ("cd ;make", None),
            ("cd \"/a\" && make", None),
            ("cd \"/a b\" && make", None),
            ("cd && make", None),
            ("cdx /w && make", None),
            ("make", None),
        ] {
            assert_eq!(split_cd(command), expected, "{command:?}");
        }
    }

    #[test]
    fn error_headline_shows_the_exit_code_and_last_line() {
        let long = "x".repeat(LINE_CHARS + 1);
        for (error, expected) in [
            (
                "Exit code 2\nsource\n\nsed: bad\n",
                "exit 2: sed: bad".to_owned(),
            ),
            ("Exit code 2", "exit 2".to_owned()),
            (
                "Agent failed: limit\ndetails",
                "Agent failed: limit".to_owned(),
            ),
            ("", String::new()),
            (long.as_str(), "x".repeat(LINE_CHARS)),
        ] {
            assert_eq!(error_headline(error), expected, "{error:?}");
        }
    }

    #[test]
    fn wait_rounds_down_to_the_largest_units() {
        let now: u64 = 1000;
        for (wait, expected) in [
            (-1, "now"),
            (0, "now"),
            (1, "in 1 s"),
            (59, "in 59 s"),
            (60, "in 1 min"),
            (3599, "in 59 min"),
            (3600, "in 1 h 0 min"),
            (86_399, "in 23 h 59 min"),
            (86_400, "in 1 d 0 h"),
            (90_061, "in 1 d 1 h"),
        ] {
            let time = now.checked_add_signed(wait).unwrap();
            assert_eq!(
                Clock {
                    now,
                    zone: TimeZone::UTC
                }
                .wait(time),
                expected,
                "wait {wait}"
            );
        }
    }

    #[test]
    fn age_treats_future_times_as_now() {
        for (time, expected) in [(940, "1 min ago"), (1000, "0 s ago"), (1001, "0 s ago")] {
            assert_eq!(
                Clock {
                    now: 1000,
                    zone: TimeZone::UTC
                }
                .age(time),
                expected,
                "time {time}"
            );
        }
    }
}
