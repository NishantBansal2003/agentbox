//! Verify log reconciliation, provider events and task history.

use super::super::tests::*;
use super::*;
use std::io::Write;
use std::time::UNIX_EPOCH;

const CALL: &[u8] =
    br#"{"type":"assistant","message":{"model":"m","content":[{"type":"tool_use","name":"Bash"}]}}"#;

#[test]
fn update_reuses_the_summary_when_the_log_has_not_changed() {
    let log = tempfile::NamedTempFile::new().unwrap();
    log.as_file().write_all(&[CALL, b"\n"].concat()).unwrap();
    let mut summary = LogSummary::default();
    summary.update(log.reopen().unwrap()).unwrap();
    summary.summary.activity = Activity::Tool("cached".into());
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(summary.summary.activity, Activity::Tool("cached".into()));
}

#[test]
fn update_counts_each_line_once() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    for _ in 0..2 {
        log.as_file().write_all(CALL).unwrap();
        log.as_file().write_all(b"\n").unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
    }
    assert_eq!(summary.summary.recent_tools.len(), 2);
}

#[test]
fn update_waits_for_a_complete_line() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file().write_all(CALL).unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert!(summary.summary.recent_tools.is_empty());
    assert_eq!(summary.offset, 0);
    log.as_file().write_all(b"\n").unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(summary.summary.recent_tools.len(), 1);
    assert_eq!(summary.offset, u64::try_from(CALL.len() + 1).unwrap());
}

#[test]
fn update_restarts_after_truncation() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file()
        .write_all(&[CALL, b"\n", CALL, b"\n"].concat())
        .unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    log.as_file().set_len(0).unwrap();
    let mut file = log.reopen().unwrap();
    file.write_all(&[CALL, b"\n"].concat()).unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(summary.summary.recent_tools.len(), 1);
}

#[test]
fn update_restarts_when_a_new_log_grew_past_the_old_one() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file().write_all(&[CALL, b"\n"].concat()).unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    log.as_file().set_len(0).unwrap();
    let other =
        br#"{"type":"assistant","message":{"model":"n","content":[{"type":"tool_use","name":"Read"}]}}"#;
    let mut file = log.reopen().unwrap();
    file.write_all(&[other.as_slice(), b"\n", other, b"\n"].concat())
        .unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    let tools: Vec<_> = summary
        .summary
        .recent_tools
        .iter()
        .map(|call| call.tool.as_str())
        .collect();
    assert_eq!(tools, ["Read", "Read"]);
}

#[test]
fn update_keeps_only_the_last_bytes_it_read() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    for _ in 0..2 {
        log.as_file().write_all(&[CALL, b"\n"].concat()).unwrap();
        summary.update(log.reopen().unwrap()).unwrap();
    }
    let all = [CALL, b"\n", CALL, b"\n"].concat();
    assert_eq!(summary.tail, all[all.len() - LOG_CHECK_BYTES..]);
}

#[test]
fn update_keeps_the_last_plain_text_line() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut summary = LogSummary::default();
    log.as_file()
        .write_all(b"Gondolin execution failed: disk \x1b[0mfull\n  \n{\"type\":\"system\"}\n{\"ignored\":true}\n")
        .unwrap();
    summary.update(log.reopen().unwrap()).unwrap();
    assert_eq!(
        summary.summary.sandbox_message.as_deref(),
        Some("Gondolin execution failed: disk [0mfull")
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
fn record_event_keeps_session_after_other_system_events() {
    let summary = summarize(&[
        r#"{"type":"system","subtype":"init","model":"m"}"#.into(),
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#.into(),
        r#"{"type":"system","subtype":"thinking_tokens"}"#.into(),
    ]);
    assert_eq!(summary.activity, Activity::Tool("Bash".into()));
    assert_eq!(summary.lead_model.as_deref(), Some("m"));
}

#[test]
fn record_event_records_lead_and_subagent_models() {
    let summary = summarize(&[
        r#"{"type":"system","subtype":"init","model":"init"}"#.into(),
        r#"{"type":"assistant","message":{"model":"lead","content":[]}}"#.into(),
        r#"{"type":"assistant","message":{"model":"<synthetic>","content":[]}}"#.into(),
        r#"{"type":"assistant","parent_tool_use_id":"a","message":{"model":"t","content":[]}}"#
            .into(),
        r#"{"type":"assistant","parent_tool_use_id":"b","message":{"model":"s","content":[]}}"#
            .into(),
        r#"{"type":"assistant","parent_tool_use_id":"a","message":{"model":"u","content":[]}}"#
            .into(),
    ]);
    assert_eq!(summary.lead_model.as_deref(), Some("lead"));
    let models: BTreeMap<_, _> = summary
        .subagents
        .iter()
        .map(|(call, model)| (call.as_str(), model.model.as_deref().unwrap()))
        .collect();
    assert_eq!(models, BTreeMap::from([("a", "u"), ("b", "s")]));
}

#[test]
fn record_event_gives_a_resumed_subagent_the_model_of_its_first_call() {
    let start = |call: &str| {
        format!(
            r#"{{"type":"system","subtype":"task_started","task_id":"x","tool_use_id":"{call}","task_type":"local_agent"}}"#
        )
    };
    let message = |model: &str| {
        format!(
            r#"{{"type":"assistant","parent_tool_use_id":"first","message":{{"model":"{model}","content":[]}}}}"#
        )
    };
    let mut summary = summarize(&[
        start("first"),
        message("m"),
        task_finished("x", "completed"),
        start("resume"),
    ]);
    let resumed = summary.tasks.last().unwrap();
    assert_eq!(resumed.call.as_deref(), Some("first"));
    assert_eq!(summary.task_model(resumed), Some("m"));
    summary.record_event(&LogEvent::parse(message("n").as_bytes()).unwrap());
    assert_eq!(summary.task_model(summary.tasks.last().unwrap()), Some("n"));
}

#[test]
fn record_event_updates_the_resumed_task() {
    let summary = summarize(&[
        task_started("x", "local_agent", "first"),
        task_finished("x", "completed"),
        task_started("x", "local_agent", "resume"),
        r#"{"type":"system","subtype":"task_progress","task_id":"x","description":"Running ls"}"#
            .into(),
        task_finished("x", "failed"),
    ]);
    let states: Vec<_> = summary
        .tasks
        .iter()
        .map(|task| {
            (
                task.progress.as_deref(),
                task.finished.as_ref().and_then(|end| end.status.as_deref()),
                task.finished.is_some(),
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            (None, Some("completed"), true),
            (Some("Running ls"), Some("failed"), true),
        ]
    );
}

#[test]
fn record_event_tracks_the_turn_and_its_session_start() {
    let running = r#"{"agentbox":"running","agent":"claude","turn":2,"turns":8}"#;
    let init =
        r#"{"type":"system","subtype":"init","model":"m","written_at":"2026-12-23T11:19:04.789Z"}"#;
    let next = r#"{"agentbox":"running","agent":"claude","turn":3,"turns":8}"#;
    for (entries, number, started) in [
        (vec![next.into()], 3, None),
        (vec![running.into(), init.into()], 2, Some(WRITTEN)),
    ] {
        let summary = summarize(&entries);
        assert_eq!(
            (summary.turn, summary.turn_started),
            (Some(Turn { number, limit: 8 }), started),
            "{entries:?}"
        );
    }
}

#[test]
fn record_event_keeps_the_error_of_the_latest_failed_turn() {
    let failed = r#"{"type":"result","is_error":true,"result":"API Error: 502"}"#;
    let succeeded = r#"{"type":"result","is_error":false,"result":"done"}"#;
    let codex = r#"{"type":"turn.failed","error":{"message":"stream lost"}}"#;
    for (lines, expected) in [
        (vec![failed], Some("API Error: 502")),
        (vec![failed, succeeded], None),
        (vec![succeeded, codex], Some("stream lost")),
        (
            vec![failed, r#"{"agentbox":"retry","until":5}"#],
            Some("API Error: 502"),
        ),
    ] {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(
            summarize(&lines).turn_error.as_deref(),
            expected,
            "{lines:?}"
        );
    }
}

#[test]
fn record_event_forgets_the_last_turns_failure_when_a_turn_starts() {
    let mut summary =
        summarize(&[r#"{"type":"result","is_error":true,"result":"API Error: 502"}"#.into()]);
    summary.record_text(b"Gondolin execution failed");
    summary.record_event(
        &LogEvent::parse(br#"{"agentbox":"running","agent":"claude","turn":2,"turns":8}"#).unwrap(),
    );
    assert_eq!((summary.turn_error, summary.sandbox_message), (None, None));
}

#[test]
fn record_event_starts_the_run_at_the_first_timed_event() {
    let summary = summarize(&[
        r#"{"agentbox":"running","agent":"claude","turn":1,"turns":8}"#.into(),
        r#"{"type":"system","subtype":"thinking_tokens"}"#.into(),
        tool_call("Bash", "toolu_1", r#"{"command":"ls"}"#),
        r#"{"type":"system","subtype":"init","written_at":"2026-12-23T12:00:00Z"}"#.into(),
    ]);
    assert_eq!(summary.run_started, Some(WRITTEN));
}

#[test]
fn record_event_names_who_made_each_tool_call() {
    let summary = summarize(&[
        tool_call(
            "Agent",
            "toolu_agent",
            r#"{"description":"Unit 02 hunter"}"#,
        ),
        subagent_call("toolu_agent", "toolu_2"),
        subagent_call("toolu_gone", "toolu_3"),
    ]);
    let agents: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| call.agent.as_str())
        .collect();
    assert_eq!(agents, ["lead", "Unit 02 hunter", "subagent"]);
}

#[test]
fn record_event_names_a_resumed_subagent_by_its_first_call() {
    let summary = summarize(&[
        tool_call(
            "Agent",
            "toolu_agent",
            r#"{"description":"Unit 14 reproduction"}"#,
        ),
        tool_call(
            "SendMessage",
            "toolu_resume",
            r#"{"description":"Resume unit 14"}"#,
        ),
        subagent_call("toolu_agent", "toolu_2"),
    ]);
    assert_eq!(summary.recent_tools[2].agent, "Unit 14 reproduction");
}

#[test]
fn record_event_names_only_subagents_the_lead_started() {
    let summary = summarize(&[
        r#"{"type":"assistant","parent_tool_use_id":"toolu_lead","message":{"content":[{"type":"tool_use","id":"toolu_nested","name":"Agent","input":{"description":"nested"}}]}}"#.into(),
        tool_call("Read", "toolu_read", r#"{"file_path":"/a"}"#),
    ]);
    assert!(summary.subagents.is_empty(), "{:?}", summary.subagents);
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
    assert_eq!(summary.activity, Activity::Tool("command_execution".into()));
}

#[test]
fn record_event_updates_activity_for_completion_without_a_start() {
    for (line, expected) in [
        (
            r#"{"type":"item.completed","item":{"type":"command_execution"}}"#,
            "command_execution",
        ),
        (r#"{"type":"item.completed"}"#, "working"),
    ] {
        let summary = summarize(&[line.into()]);
        assert_eq!(summary.activity, Activity::Tool(expected.into()), "{line}");
        assert!(summary.recent_tools.is_empty(), "{line}");
    }
}

#[test]
fn record_event_shows_server_and_mcp_tools() {
    for kind in ["server_tool_use", "mcp_tool_use"] {
        let line = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"{kind}","name":"Search"}}]}}}}"#
        );
        let summary = summarize(&[line]);
        assert_eq!(summary.activity, Activity::Tool("Search".into()), "{kind}");
        assert_eq!(summary.recent_tools[0].tool, "Search", "{kind}");
    }
}

#[test]
fn record_event_ignores_text_replies_in_recent_tools() {
    let summary = summarize(&[
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#.into(),
    ]);
    assert!(summary.recent_tools.is_empty());
    assert_eq!(summary.activity, Activity::Responding);
}

#[test]
fn record_event_keeps_the_latest_tool_calls() {
    let lines: Vec<_> = (0..=TOOL_HISTORY)
        .map(|index| {
            tool_call(
                "Bash",
                &format!("toolu_{index}"),
                &format!(r#"{{"command":"echo {index}"}}"#),
            )
        })
        .collect();
    let summary = summarize(&lines);
    let commands: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| call.command.as_deref().unwrap())
        .collect();
    let expected: Vec<_> = (1..=TOOL_HISTORY)
        .map(|index| format!("echo {index}"))
        .collect();
    assert_eq!(commands, expected);
}

#[test]
fn record_event_cuts_long_commands() {
    let command = "é".repeat(COMMAND_CHARS + 1);
    let summary = summarize(&[tool_call(
        "Bash",
        "toolu_1",
        &format!(r#"{{"command":"{command}"}}"#),
    )]);
    let kept = summary.recent_tools[0].command.as_deref().unwrap();
    assert_eq!(kept.chars().count(), COMMAND_CHARS);
}

#[test]
fn record_event_marks_the_failed_call() {
    let summary = summarize(&[
        tool_call("Bash", "toolu_1", r#"{"command":"make"}"#),
        tool_call("Bash", "toolu_2", r#"{"command":"ls"}"#),
        tool_result("toolu_1", r#"[{"type":"text","text":"exit 2"}]"#),
        tool_result("unknown", r#""ignored""#),
    ]);
    let errors: Vec<_> = summary
        .recent_tools
        .iter()
        .map(|call| call.error.as_deref())
        .collect();
    assert_eq!(errors, [Some("exit 2"), None]);
}

#[test]
fn record_event_tracks_subagents_and_background_commands() {
    let summary = summarize(&[
        task_started("a", "local_agent", "Unit 02 hunter"),
        task_started("b", "local_bash", "docker build"),
        task_started("c", "foreground", "ls"),
        task_finished("a", "completed"),
        task_finished("unknown", "completed"),
    ]);
    let tasks: Vec<_> = summary
        .tasks
        .iter()
        .map(|task| {
            (
                task.id.as_str(),
                task.subagent,
                task.finished.is_some(),
                task.finished.as_ref().and_then(|end| end.status.as_deref()),
                task.started,
                task.finished.as_ref().and_then(|end| end.ended),
            )
        })
        .collect();
    assert_eq!(
        tasks,
        [
            (
                "a",
                true,
                true,
                Some("completed"),
                Some(WRITTEN),
                Some(WRITTEN + 656)
            ),
            ("b", false, false, None, Some(WRITTEN), None),
        ]
    );
}

#[test]
fn record_event_ignores_invalid_task_starts() {
    for fields in [
        r#""task_type":"local_agent""#,
        r#""task_id":1,"task_type":"local_agent""#,
        r#""task_id":"a""#,
        r#""task_id":"a","task_type":"unknown""#,
    ] {
        let line = format!(r#"{{"type":"system","subtype":"task_started",{fields}}}"#);
        assert!(summarize(&[line]).tasks.is_empty(), "{fields}");
    }
}

#[test]
fn record_event_keeps_a_task_without_a_valid_call_id() {
    let summary = summarize(&[
        r#"{"type":"system","subtype":"task_started","task_id":"a","task_type":"local_agent","tool_use_id":1}"#.into(),
    ]);
    assert_eq!(summary.tasks.len(), 1);
    assert_eq!(summary.tasks[0].call, None);
}

#[test]
fn record_event_records_what_a_subagent_does_now() {
    let mut summary = summarize(&[
        task_started("a", "local_agent", "Unit 02 hunter"),
        r#"{"type":"system","subtype":"task_progress","task_id":"a","description":"Running ls"}"#
            .into(),
        r#"{"type":"system","subtype":"task_progress","task_id":"gone","description":"x"}"#.into(),
    ]);
    assert_eq!(summary.tasks[0].progress.as_deref(), Some("Running ls"));
    summary.record_event(
        &LogEvent::parse(br#"{"type":"system","subtype":"task_progress","task_id":"a"}"#).unwrap(),
    );
    assert_eq!(summary.tasks[0].progress, None);
}

#[test]
fn record_event_finishes_a_task_without_a_status() {
    let summary = summarize(&[
        task_started("a", "local_agent", "review"),
        r#"{"type":"system","subtype":"task_notification","task_id":"a"}"#.into(),
    ]);
    assert_eq!(summary.tasks[0].finished.as_ref().unwrap().status, None);
}

#[test]
fn record_event_keeps_the_reason_only_for_a_failed_task() {
    let summary = summarize(&[
        task_started("a", "local_agent", "x"),
        task_started("b", "local_bash", "x"),
        r#"{"type":"system","subtype":"task_notification","task_id":"a","status":"failed","summary":"limit hit"}"#.into(),
        r#"{"type":"system","subtype":"task_notification","task_id":"b","status":"completed","summary":"x"}"#.into(),
    ]);
    let failures: Vec<_> = summary
        .tasks
        .iter()
        .map(|task| {
            task.finished
                .as_ref()
                .and_then(|end| end.failure.as_deref())
        })
        .collect();
    assert_eq!(failures, [Some("limit hit"), None]);
}

#[test]
fn record_event_keeps_running_tasks_and_the_latest_finished() {
    let running = "running";
    let mut lines = vec![task_started(running, "local_agent", "x")];
    for index in 0..=FINISHED_TASKS {
        let id = index.to_string();
        lines.push(task_started(&id, "local_bash", "x"));
        lines.push(task_finished(&id, "completed"));
    }
    let summary = summarize(&lines);
    let ids: Vec<_> = summary.tasks.iter().map(|task| task.id.clone()).collect();
    let mut expected = vec![running.to_owned()];
    expected.extend((1..=FINISHED_TASKS).map(|index| index.to_string()));
    assert_eq!(ids, expected);
}

#[test]
fn record_event_keeps_quota_usage_missing_from_a_later_report() {
    let summary = summarize(&[
        r#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":100,"unifiedWindows":{"five_hour":{"utilization":0.35,"resetsAt":100}}}}"#.into(),
        r#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":200}}"#.into(),
    ]);
    let quota = &summary.quotas["five_hour"];
    assert_eq!((quota.used, quota.reset), (Some(0.35), Some(200)));
}

#[test]
fn record_event_prefers_per_window_usage() {
    let line = r#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":1,"unifiedWindows":{"five_hour":{"utilization":0.35,"resetsAt":100},"seven_day":{"utilization":"high","resetsAt":200.9},"bad":5}}}"#;
    let summary = summarize(&[line.into()]);
    let windows: Vec<_> = summary
        .quotas
        .iter()
        .map(|(name, q)| (name.as_str(), q.used, q.reset))
        .collect();
    assert_eq!(
        windows,
        [
            ("five_hour", Some(0.35), Some(100)),
            ("seven_day", None, Some(200))
        ]
    );
}

#[test]
fn record_event_falls_back_to_the_event_window() {
    for (info, expected) in [
        (
            r#"{"rateLimitType":"five_hour","resetsAt":100}"#,
            ("five_hour", None, Some(100)),
        ),
        (r#"{"resetsAt":null}"#, ("quota", None, None)),
        (
            r#"{"rateLimitType":"weekly","resetsAt":7,"unifiedWindows":[]}"#,
            ("weekly", None, Some(7)),
        ),
    ] {
        let line = format!(r#"{{"type":"rate_limit_event","rate_limit_info":{info}}}"#);
        let summary = summarize(&[line]);
        let windows: Vec<_> = summary
            .quotas
            .iter()
            .map(|(name, q)| (name.as_str(), q.used, q.reset))
            .collect();
        assert_eq!(windows, [expected], "{info}");
    }
}

#[test]
fn tool_rows_merges_repeated_calls_except_failures() {
    let mut lines = vec![tool_call("Read", "toolu_a", r#"{"file_path":"/a"}"#)];
    lines.extend(
        (0..3).map(|index| tool_call("Read", &format!("toolu_{index}"), r#"{"file_path":"/b"}"#)),
    );
    lines.push(tool_result("toolu_2", r#""gone""#));
    let summary = summarize(&lines);
    let rows: Vec<_> = summary
        .tool_rows()
        .iter()
        .map(|(call, count)| (call.id.as_deref().unwrap().to_owned(), *count))
        .collect();
    assert_eq!(
        rows,
        [
            ("toolu_2".to_owned(), 1),
            ("toolu_1".to_owned(), 2),
            ("toolu_a".to_owned(), 1)
        ]
    );
}

#[test]
fn tool_rows_limits_distinct_calls() {
    let lines: Vec<_> = (0..=RECENT_TOOLS)
        .map(|index| {
            tool_call(
                "Read",
                &format!("toolu_{index}"),
                &format!(r#"{{"file_path":"/{index}"}}"#),
            )
        })
        .collect();
    let summary = summarize(&lines);
    let rows = summary.tool_rows();
    assert_eq!(rows.len(), RECENT_TOOLS);
    assert_eq!(rows.last().unwrap().0.id.as_deref(), Some("toolu_1"));
}

#[test]
fn keep_error_keeps_the_first_line_and_the_end() {
    let short = "e".repeat(ERROR_CHARS);
    assert_eq!(keep_error(&format!(" {short}\n")), short);
    let tail = format!("{}\nlast", "é".repeat(ERROR_CHARS - 5));
    let long = format!("Exit code 1\nskipped\n{tail}");
    assert_eq!(keep_error(&long), format!("Exit code 1\n…\n{tail}"));
}
