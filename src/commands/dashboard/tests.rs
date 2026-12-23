//! Test log summaries, quota and tool activity, and page rendering.

use super::*;
use std::io::Write as _;

const TURN: &[u8] =
    br#"{"type":"turn.completed","model":"m","usage":{"input_tokens":5,"output_tokens":2}}"#;

#[test]
fn update_counts_each_line_once() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    for _ in 0..2 {
        log.as_file().write_all(TURN).unwrap();
        log.as_file().write_all(b"\n").unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
    }
    assert_eq!(summary.summary.usage_by_model["m"].input, 10);
}

#[test]
fn update_waits_for_a_complete_line() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file().write_all(TURN).unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert!(summary.summary.usage_by_model.is_empty());
    assert_eq!(summary.offset, 0);
    log.as_file().write_all(b"\n").unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(summary.summary.usage_by_model["m"].input, 5);
    assert_eq!(summary.offset, u64::try_from(TURN.len() + 1).unwrap());
}

#[test]
fn update_restarts_after_truncation() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file()
        .write_all(&[TURN, b"\n", TURN, b"\n"].concat())
        .unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    log.as_file().set_len(0).unwrap();
    let mut file = log.reopen().unwrap();
    file.write_all(&[TURN, b"\n"].concat()).unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(summary.summary.usage_by_model["m"].input, 5);
}

#[test]
fn record_event_keeps_session_after_other_system_events() {
    let mut summary = RunSummary::default();
    for line in [
        br#"{"type":"system","subtype":"init","model":"m"}"#.as_slice(),
        br#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
        br#"{"type":"system","subtype":"thinking_tokens"}"#,
    ] {
        summary.record_event(&LogEvent::parse(line).unwrap());
    }
    assert_eq!(summary.activity, "Bash");
    assert_eq!(summary.active_model, "m");
}

#[test]
fn record_event_marks_subagent_tool_calls() {
    let mut summary = RunSummary::default();
    for line in [
        br#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Agent"}]}}"#
            .as_slice(),
        br#"{"type":"assistant","parent_tool_use_id":"t","message":{"content":[{"type":"tool_use","name":"Read"}]}}"#,
    ] {
        summary.record_event(&LogEvent::parse(line).unwrap());
    }
    let calls: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| (call.subagent, call.tool.as_str()))
        .collect();
    assert_eq!(calls, [(false, "Agent"), (true, "Read")]);
}

#[test]
fn record_event_lists_a_codex_item_once() {
    let mut summary = RunSummary::default();
    for line in [
        br#"{"type":"item.started","item":{"type":"command_execution"}}"#.as_slice(),
        br#"{"type":"item.completed","item":{"type":"command_execution"}}"#,
    ] {
        summary.record_event(&LogEvent::parse(line).unwrap());
        assert_eq!(
            summary.recent_tools.len(),
            1,
            "{}",
            String::from_utf8_lossy(line)
        );
    }
    assert_eq!(summary.activity, "command_execution");
}

#[test]
fn record_event_ignores_text_replies_in_recent_tools() {
    let mut summary = RunSummary::default();
    let line = br#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#;
    summary.record_event(&LogEvent::parse(line).unwrap());
    assert!(summary.recent_tools.is_empty());
    assert_eq!(summary.activity, "responding");
}

#[test]
fn record_event_keeps_the_latest_tool_calls() {
    let mut summary = RunSummary::default();
    for index in 0..=RECENT_TOOLS {
        let line = tool_call(
            "Bash",
            &format!("toolu_{index}"),
            &format!(r#"{{"command":"echo {index}"}}"#),
        );
        summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    }
    let commands: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| call.command.as_deref().unwrap())
        .collect();
    let expected: Vec<_> = (1..=RECENT_TOOLS)
        .map(|index| format!("echo {index}"))
        .collect();
    assert_eq!(commands, expected);
}

#[test]
fn record_event_cuts_long_commands() {
    let mut summary = RunSummary::default();
    let command = "é".repeat(COMMAND_CHARS + 1);
    let line = tool_call("Bash", "toolu_1", &format!(r#"{{"command":"{command}"}}"#));
    summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    let kept = summary.recent_tools[0].command.as_deref().unwrap();
    assert_eq!(kept.chars().count(), COMMAND_CHARS);
}

#[test]
fn record_event_marks_the_failed_call() {
    let mut summary = RunSummary::default();
    for line in [
        tool_call("Bash", "toolu_1", r#"{"command":"make"}"#),
        tool_call("Bash", "toolu_2", r#"{"command":"ls"}"#),
        tool_result("toolu_1", r#"[{"type":"text","text":"exit 2"}]"#),
    ] {
        summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    }
    let errors: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| call.error.as_deref())
        .collect();
    assert_eq!(errors, [Some("exit 2"), None]);
    let failed = &summary.recent_errors[0];
    assert_eq!(
        (failed.command.as_deref(), failed.error.as_deref()),
        (Some("make"), Some("exit 2"))
    );
    assert_eq!(summary.failed_calls, 1);
}

#[test]
fn record_event_lists_a_failed_earlier_call() {
    let mut summary = RunSummary::default();
    let line = tool_result("toolu_gone", r#""no such file""#);
    summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    let failed = &summary.recent_errors[0];
    assert_eq!(
        (
            failed.tool.as_str(),
            failed.command.as_deref(),
            failed.error.as_deref()
        ),
        ("earlier call", None, Some("no such file"))
    );
}

#[test]
fn record_event_keeps_the_latest_errors_and_counts_all() {
    let mut summary = RunSummary::default();
    for index in 0..=RECENT_ERRORS {
        let line = tool_result(&format!("toolu_{index}"), &format!(r#""error {index}""#));
        summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    }
    let errors: Vec<_> = summary
        .recent_errors
        .iter()
        .map(|call| call.error.as_deref().unwrap())
        .collect();
    let expected: Vec<_> = (1..=RECENT_ERRORS)
        .map(|index| format!("error {index}"))
        .collect();
    assert_eq!(errors, expected);
    assert_eq!(
        summary.failed_calls,
        u64::try_from(RECENT_ERRORS + 1).unwrap()
    );
}

#[test]
fn record_event_cuts_long_errors() {
    let mut summary = RunSummary::default();
    let output = "é".repeat(ERROR_CHARS + 1);
    let line = tool_result("toolu_1", &format!(r#""{output}""#));
    summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    let kept = summary.recent_errors[0].error.as_deref().unwrap();
    assert_eq!(kept.chars().count(), ERROR_CHARS);
}

#[test]
fn record_event_tracks_subagents_and_background_commands() {
    let mut summary = RunSummary::default();
    for line in [
        task_started("a", "local_agent", "Unit 02 hunter"),
        task_started("b", "local_bash", "docker build"),
        task_started("c", "foreground", "ls"),
        task_finished("a", "completed"),
        task_finished("unknown", "completed"),
    ] {
        summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    }
    let tasks: Vec<_> = summary
        .tasks
        .iter()
        .map(|task| {
            (
                task.id.as_str(),
                task.subagent,
                task.finished,
                task.status.as_deref(),
                task.started,
            )
        })
        .collect();
    assert_eq!(
        tasks,
        [
            ("a", true, true, Some("completed"), Some(1_798_024_744)),
            ("b", false, false, None, Some(1_798_024_744)),
        ]
    );
}

#[test]
fn record_event_keeps_running_tasks_and_the_latest_finished() {
    let mut summary = RunSummary::default();
    let running = "running";
    summary.record_event(
        &LogEvent::parse(task_started(running, "local_agent", "x").as_bytes()).unwrap(),
    );
    for index in 0..=FINISHED_TASKS {
        let id = index.to_string();
        for line in [
            task_started(&id, "local_bash", "x"),
            task_finished(&id, "completed"),
        ] {
            summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
        }
    }
    let ids: Vec<_> = summary.tasks.iter().map(|task| task.id.clone()).collect();
    let mut expected = vec![running.to_owned()];
    expected.extend((1..=FINISHED_TASKS).map(|index| index.to_string()));
    assert_eq!(ids, expected);
}

#[test]
fn record_event_tracks_the_turn_and_its_session_start() {
    let mut summary = RunSummary::default();
    for line in [
        br#"{"agentbox":"running","agent":"claude","turn":2}"#.as_slice(),
        br#"{"type":"system","subtype":"init","model":"m","written_at":"2026-12-23T11:19:04.789Z"}"#,
    ] {
        summary.record_event(&LogEvent::parse(line).unwrap());
    }
    assert_eq!(
        (summary.turn, summary.turn_started),
        (Some(2), Some(1_798_024_744))
    );
}

#[test]
fn update_records_when_the_log_last_changed() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    summary.update(log.reopen().unwrap()).unwrap();
    let modified = log.as_file().metadata().unwrap().modified().unwrap();
    let expected = modified.duration_since(UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(summary.summary.last_output, Some(expected));
}

#[test]
fn record_event_keeps_quota_usage_missing_from_a_later_report() {
    let mut summary = RunSummary::default();
    for line in [
        br#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":100,"unifiedWindows":{"five_hour":{"utilization":0.35,"resetsAt":100}}}}"#
            .as_slice(),
        br#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":200}}"#,
    ] {
        summary.record_event(&LogEvent::parse(line).unwrap());
    }
    let quota = &summary.quotas["five_hour"];
    assert_eq!((quota.used, quota.reset), (Some(0.35), Some(200)));
}

#[test]
fn render_shows_usage_resets_errors_and_escaped_commands() {
    let mut summary = RunSummary::default();
    for line in [
        r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"seven_day":{"utilization":0.544,"resetsAt":3700}}}}"#.to_owned(),
        tool_call("Bash", "toolu_1", r#"{"command":"grep <a> & <b>"}"#),
        tool_result("toolu_1", r#""bad <c>""#),
    ] {
        summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    }
    let mut html = String::new();
    summary.render_details(&mut html, 100);
    for expected in [
        "<td class=fit>seven_day</td><td class=fit>54%</td>",
        "<td>in 1 h 0 min</td>",
        "<h3>Recent errors (1 failed tool calls)</h3>",
        "<h3>Recent tool calls</h3>",
        "<tr class=failed><td class=\"fit agent\">lead</td><td class=fit>Bash</td>\
         <td><code>grep &lt;a&gt; &amp; &lt;b&gt;</code><div>Error: <code>bad &lt;c&gt;</code></div>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
}

#[test]
fn render_shows_only_activity_for_an_empty_summary() {
    let mut html = String::new();
    RunSummary::default().render_activity(&mut html, 100);
    RunSummary::default().render_details(&mut html, 100);
    assert_eq!(html, "<p>Activity: </p>");
}

#[test]
fn render_activity_shows_the_turn_and_its_timing() {
    let summary = RunSummary {
        turn: Some(2),
        turn_started: Some(3700),
        last_output: Some(7295),
        ..RunSummary::default()
    };
    let mut html = String::new();
    summary.render_activity(&mut html, 7300);
    assert!(
        html.contains(
            "<p class=note>Turn 2 · session started 1 h 0 min ago · last output 5 s ago</p>"
        ),
        "{html}"
    );
}

#[test]
fn render_details_lists_running_tasks_before_the_newest_finished() {
    let mut summary = RunSummary::default();
    for line in [
        task_started("a", "local_agent", "Unit 02 hunter"),
        task_started("b", "local_bash", "docker build"),
        task_started("c", "local_agent", "Unit 03 hunter"),
        task_finished("a", "completed"),
        task_finished("b", "failed"),
    ] {
        summary.record_event(&LogEvent::parse(line.as_bytes()).unwrap());
    }
    let mut html = String::new();
    summary.render_details(&mut html, 1_798_024_804);
    let order: Vec<_> = ["Unit 03 hunter", "docker build", "Unit 02 hunter"]
        .iter()
        .map(|text| html.find(text).unwrap())
        .collect();
    assert!(order.is_sorted(), "{html}");
    for expected in [
        "<h3>Subagents and background commands (1 running)</h3>",
        "<td class=\"fit agent\">command</td><td><code>docker build</code></td><td class=fit>failed</td><td class=fit>started 1 min ago</td>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
}

#[test]
fn render_used_clamps_the_percentage() {
    for (used, expected) in [
        (None, "<td class=fit></td><td class=fit></td>"),
        (Some(0.0), "<td class=fit>0%</td>"),
        (Some(-0.2), "<td class=fit>0%</td>"),
        (Some(0.355), "<td class=fit>36%</td>"),
        (Some(1.0), "<td class=fit>100%</td>"),
        (Some(1.7), "<td class=fit>100%</td>"),
    ] {
        let mut html = String::new();
        render_used(&mut html, used);
        assert!(html.starts_with(expected), "{used:?}: {html}");
    }
}

#[test]
fn render_text_expands_long_or_multiline_text() {
    let long = "x".repeat(LINE_CHARS + 1);
    let cut_line = "x".repeat(LINE_CHARS);
    for (text, expected) in [
        ("  ls -la \n", "<code>ls -la</code>".to_owned()),
        (
            "cd /x\nmake <all>",
            "<details><summary><code>cd /x</code> …</summary><pre>cd /x\nmake &lt;all&gt;</pre></details>"
                .to_owned(),
        ),
        (
            long.as_str(),
            format!("<details><summary><code>{cut_line}</code> …</summary><pre>{long}</pre></details>"),
        ),
    ] {
        let mut html = String::new();
        render_text(&mut html, text);
        assert_eq!(html, expected, "{text:?}");
    }
}

#[test]
fn format_wait_rounds_down_to_the_largest_units() {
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
        assert_eq!(format_wait(time, now), expected, "wait {wait}");
    }
}

#[test]
fn format_age_treats_future_times_as_now() {
    for (time, expected) in [(940, "1 min ago"), (1000, "0 s ago"), (1001, "0 s ago")] {
        assert_eq!(format_age(time, 1000), expected, "time {time}");
    }
}

#[test]
fn render_vm_shows_use_against_the_limits() {
    let plan: Request = serde_json::from_str(
        r#"{"sdk":"/s","image":"/i","command":[],"references":[],"host_path_references":[],
            "memory_gib":8,"disk_gib":40,"cpus":4}"#,
    )
    .unwrap();
    let usage = VmUse {
        cpu: Some(0.5),
        memory: Some(2 * 1_073_741_824),
        disk: Some(10 * 1_073_741_824),
    };
    let mut html = String::new();
    render_vm(&mut html, &usage, &plan);
    for expected in [
        "<td class=fit>CPU</td><td class=fit>50%</td>",
        "<td>of 4 vCPUs</td>",
        "<td class=fit>Memory</td><td class=fit>25%</td>",
        "<td>2.0 GiB of 8 GiB</td>",
        "<td class=fit>Disk</td><td class=fit>25%</td>",
        "<td>10.0 GiB of 40 GiB</td>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
}

#[test]
fn render_vm_shows_what_it_could_measure() {
    let plan: Request = serde_json::from_str(
        r#"{"sdk":"/s","image":"/i","command":[],"references":[],"host_path_references":[]}"#,
    )
    .unwrap();
    let usage = VmUse {
        disk: Some(1_073_741_824),
        ..VmUse::default()
    };
    let mut html = String::new();
    render_vm(&mut html, &usage, &plan);
    for expected in [
        "<td class=fit>CPU</td><td class=fit></td><td class=fit></td><td>of one core</td>",
        "<td class=fit>Memory</td><td class=fit></td><td class=fit></td><td></td>",
        "<td class=fit>Disk</td><td class=fit></td><td class=fit></td><td>1.0 GiB</td>",
    ] {
        assert!(html.contains(expected), "{expected} missing from {html}");
    }
}

#[test]
fn sample_measures_the_process_that_runs_the_disk() {
    let disk = tempfile::NamedTempFile::new().unwrap();
    disk.as_file().write_all(&[1; 8192]).unwrap();
    disk.as_file().sync_all().unwrap();
    let drive = format!("file={},format=raw", disk.path().display());
    let mut vm = std::process::Command::new("sh")
        .args(["-c", "sleep 30", &drive])
        .spawn()
        .unwrap();
    let mut monitor = VmMonitor::default();
    let first = monitor.sample(disk.path(), Some(1));
    let second = monitor.sample(disk.path(), Some(1));
    vm.kill().unwrap();
    vm.wait().unwrap();
    assert_eq!(monitor.pid, Some(vm.id()));
    assert!(first.cpu.is_none());
    assert!(second.cpu.is_some());
    assert!(second.memory.is_some_and(|bytes| bytes > 0));
    assert!(second.disk.is_some_and(|bytes| bytes >= 8192));
}

#[test]
fn sample_forgets_a_process_that_exited() {
    let disk = tempfile::NamedTempFile::new().unwrap();
    let mut monitor = VmMonitor {
        pid: Some(u32::MAX),
        last_cpu: Some((5, Instant::now())),
        cpu: Some(0.5),
    };
    let usage = monitor.sample(disk.path(), Some(1));
    assert_eq!(
        (monitor.pid, monitor.cpu, usage.cpu, usage.memory),
        (None, None, None, None)
    );
    assert!(usage.disk.is_some());
}

#[test]
fn cmdline_uses_disk_requires_the_whole_drive_path() {
    let disk = Path::new("/state/disk.ext4");
    for (cmdline, expected) in [
        (
            b"qemu\0-drive\0file=/state/disk.ext4,format=raw\0".as_slice(),
            true,
        ),
        (b"qemu\0file=/state/disk.ext4", true),
        (b"qemu\0file=/state/disk.ext4x,format=raw", false),
        (b"qemu\0-kernel\0/state/disk.ext4", false),
        (b"qemu\0xfile=/state/disk.ext4", false),
        (b"", false),
    ] {
        assert_eq!(cmdline_uses_disk(cmdline, disk), expected, "{cmdline:?}");
    }
}

#[test]
fn cpu_ticks_counts_fields_after_the_process_name() {
    let tail = "S 1 2 3 4 5 6 7 8 9 10 250 50 0 0";
    for (stat, expected) in [
        (format!("42 (qemu) {tail}"), Some(300)),
        (format!("42 (a) (b c) {tail}"), Some(300)),
        ("42 (qemu) S 1 2 3 4 5 6 7 8 9 10 250".to_owned(), None),
        ("42 (qemu) S 1 2 3 4 5 6 7 8 9 10 x 50".to_owned(), None),
        ("no name".to_owned(), None),
    ] {
        assert_eq!(cpu_ticks(&stat), expected, "{stat}");
    }
}

#[test]
fn resident_bytes_reads_vmrss() {
    for (status, expected) in [
        ("Name:\tqemu\nVmRSS:\t  2048 kB\n", Some(2_097_152)),
        ("VmRSS:\t2048 MB\n", None),
        ("VmRSS:\tlots kB\n", None),
        ("Name:\tqemu\n", None),
    ] {
        assert_eq!(resident_bytes(status), expected, "{status:?}");
    }
}

#[test]
fn cpu_fraction_divides_by_wall_time_and_cores() {
    let second = Duration::from_secs(1);
    for (ticks, elapsed, cpus, expected) in [
        (400, second, 4, Some(1.0)),
        (100, second * 2, 4, Some(0.125)),
        (0, second, 4, Some(0.0)),
        (100, Duration::ZERO, 4, None),
        (100, second, 0, None),
        (u64::from(u32::MAX) + 1, second, 4, None),
    ] {
        assert_eq!(
            cpu_fraction(ticks, elapsed, 100, cpus),
            expected,
            "{ticks} {elapsed:?} {cpus}"
        );
    }
}

fn tool_call(tool: &str, id: &str, input: &str) -> String {
    format!(
        r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"{tool}","input":{input}}}]}}}}"#
    )
}

fn tool_result(id: &str, content: &str) -> String {
    format!(
        r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","is_error":true,"content":{content}}}]}}}}"#
    )
}

fn task_started(id: &str, kind: &str, description: &str) -> String {
    format!(
        r#"{{"type":"system","subtype":"task_started","task_id":"{id}","task_type":"{kind}","description":"{description}","written_at":"2026-12-23T11:19:04.789Z"}}"#
    )
}

fn task_finished(id: &str, status: &str) -> String {
    format!(
        r#"{{"type":"system","subtype":"task_notification","task_id":"{id}","status":"{status}","written_at":"2026-12-23T11:30:00Z"}}"#
    )
}
