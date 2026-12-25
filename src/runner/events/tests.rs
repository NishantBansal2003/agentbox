//! Test provider event parsing and turn outcome classification.

use super::*;

#[test]
fn parse_requires_a_complete_object() {
    for line in [
        r#"["running",60,"turn.completed"]"#,
        r#"{"type":"result""#,
        "plain text",
    ] {
        assert!(LogEvent::parse(line.as_bytes()).is_none(), "{line}");
    }
    assert!(LogEvent::parse(b"  {\"type\":\"result\"}\n").is_some());
}

#[test]
fn turn_outcome_requests_login_when_claude_session_expires() {
    let event: LogEvent =
        serde_json::from_str(r#"{"type":"result","is_error":true,"result":"Login expired"}"#)
            .unwrap();
    assert_eq!(event.turn_outcome(1000), Some(Outcome::Login));
}

#[test]
fn turn_outcome_uses_provider_errors_with_optional_malformed_fields() {
    for line in [
        r#"{"type":"error","message":"invalid_api_key","usage":"unknown"}"#,
        r#"{"type":"turn.failed","error":"invalid_api_key","model":[]}"#,
        r#"{"type":"turn.failed","error":{"code":"invalid_api_key","message":19}}"#,
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.turn_outcome(1000), Some(Outcome::Login), "{line}");
    }
}

#[test]
fn turn_outcome_distinguishes_nested_reset_values() {
    const NOW: u64 = 1000;
    for (line, expected) in [
        (
            r#"{"type":"error","error":{"message":"rate limit"},"resets_at":1200}"#,
            1320,
        ),
        (
            r#"{"type":"error","error":{"message":"rate limit","resets_at":1250},"resets_at":1200}"#,
            1370,
        ),
        (
            r#"{"type":"error","error":{"message":"limit reached|1900000000","resets_at":null},"resets_at":1200}"#,
            1_900_000_120,
        ),
        (
            r#"{"type":"error","error":{"message":"limit reached|1900000000","resets_at":false},"resets_at":1200}"#,
            2800,
        ),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(
            event.turn_outcome(NOW),
            Some(Outcome::Limited(expected)),
            "{line}"
        );
    }
}

#[test]
fn turn_outcome_ignores_positional_provider_fields() {
    let event = LogEvent::parse(
        br#"{"type":"rate_limit_event","rate_limit_info":["rejected","weekly",1200]}"#,
    )
    .unwrap();
    assert_eq!(event.turn_outcome(1000), None);

    let event = LogEvent::parse(br#"{"type":"turn.failed","error":["invalid_api_key",null,null]}"#)
        .unwrap();
    assert_eq!(event.turn_outcome(1000), Some(Outcome::Failed));
}

#[test]
fn is_provider_event_requires_an_event_name_and_no_supervisor_phase() {
    for (line, expected) in [
        (r#"{"type":"new.provider.event"}"#, true),
        (r#"{"type":"new.provider.event","agentbox":null}"#, true),
        (
            r#"{"type":"new.provider.event","agentbox":"running"}"#,
            false,
        ),
        (r#"{"type":"new.provider.event","agentbox":42}"#, false),
        (r#"{"type":42}"#, false),
        (r#"{"type":{"error":null}}"#, false),
        (r#"{"type":null}"#, false),
        (r#"{"type":["result"]}"#, false),
        (r#"{"type":""}"#, true),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.is_provider_event(), expected, "{line}");
    }
}

#[test]
fn classify_stderr_requests_login_when_claude_reaches_sign_in_time_limit() {
    assert_eq!(
        classify_stderr("Login reached its time limit", 1000),
        Outcome::Login
    );
}

#[test]
fn windows_prefers_per_window_usage() {
    let line = br#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":1,"unifiedWindows":{"five_hour":{"utilization":0.35,"resetsAt":100},"seven_day":{"utilization":"high","resetsAt":200.9},"bad":5}}}"#;
    let event = LogEvent::parse(line).unwrap();
    let windows = event.rate_limit_info.as_ref().unwrap().windows();
    assert_eq!(
        windows,
        [
            ("five_hour", Some(0.35), Some(100)),
            ("seven_day", None, Some(200))
        ]
    );
}

#[test]
fn windows_falls_back_to_the_event_window() {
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
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        let windows = event.rate_limit_info.as_ref().unwrap().windows();
        assert_eq!(windows, [expected], "{info}");
    }
}

#[test]
fn assistant_tool_command_prefers_the_command_then_target_then_description() {
    for (input, expected) in [
        (
            r#"{"description":"list files","command":"ls\nwc -l","file_path":"/a"}"#,
            Some("ls\nwc -l"),
        ),
        (r#"{"command":"  ","file_path":"/a/b.go"}"#, Some("/a/b.go")),
        (r#"{"command":7,"pattern":"fn main"}"#, Some("fn main")),
        (r#"{"description":"review unit 2"}"#, Some("review unit 2")),
        (r#"{"prompt":"secret"}"#, None),
        (r#""ls""#, None),
    ] {
        let line = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"toolu_1","name":"Bash","input":{input}}}]}}}}"#
        );
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.assistant_tool_command(), expected, "{input}");
        assert_eq!(event.assistant_tool_id(), Some("toolu_1"), "{input}");
    }
}

#[test]
fn tool_errors_reads_failed_results_only() {
    let line = br#"{"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"a","is_error":true,"content":"boom"},
        {"type":"tool_result","tool_use_id":"b","is_error":false,"content":"fine"},
        {"type":"tool_result","tool_use_id":"c","is_error":true,"content":[{"type":"text","text":"one"},{"type":"image"},{"type":"text","text":"two"}]},
        {"type":"tool_result","tool_use_id":"d","is_error":true},
        {"type":"tool_result","is_error":true,"content":"no id"},
        {"type":"text","tool_use_id":"e","is_error":true,"content":"not a result"},
        7
    ]}}"#;
    let event = LogEvent::parse(line).unwrap();
    assert_eq!(
        event.tool_errors(),
        [
            ("a", "boom".to_owned()),
            ("c", "one\ntwo".to_owned()),
            ("d", String::new())
        ]
    );
}

#[test]
fn tool_errors_ignores_messages_without_content_blocks() {
    for line in [r#"{"type":"user","message":"text"}"#, r#"{"type":"user"}"#] {
        assert!(
            LogEvent::parse(line.as_bytes())
                .unwrap()
                .tool_errors()
                .is_empty(),
            "{line}"
        );
    }
}

#[test]
fn parent_tool_use_id_names_the_subagent_call() {
    for (line, expected) in [
        (
            r#"{"type":"assistant","parent_tool_use_id":"toolu_1"}"#,
            Some("toolu_1"),
        ),
        (r#"{"type":"assistant","parent_tool_use_id":null}"#, None),
        (r#"{"type":"assistant"}"#, None),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.parent_tool_use_id(), expected, "{line}");
    }
}

#[test]
fn written_at_reads_rfc_3339_times() {
    for (time, expected) in [
        (r#""2026-12-23T11:19:04.789Z""#, Some(1_798_024_744)),
        (r#""2026-12-23T16:49:04+05:30""#, Some(1_798_024_744)),
        (r#""1969-12-31T23:59:59Z""#, None),
        (r#""2026-12-23 11:19:04""#, None),
        (r#""2024-03-10T02:05-04""#, None),
        (
            r#""2026-12-23T11:19:04.123456789123Z""#,
            Some(1_798_024_744),
        ),
        (r#""2026-12-23T11:19:04Z[UTC]""#, None),
        (r#""2016-12-31T23:59:60Z""#, Some(1_483_228_799)),
        ("1798024744", None),
    ] {
        let line = format!(r#"{{"type":"system","written_at":{time}}}"#);
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.written_at(), expected, "{time}");
    }
}

#[test]
fn written_at_falls_back_to_the_message_timestamp() {
    for (line, expected) in [
        (
            r#"{"type":"assistant","timestamp":"2026-12-23T11:19:04.789Z"}"#,
            Some(1_798_024_744),
        ),
        (
            r#"{"type":"system","written_at":"2026-12-23T11:19:04Z","timestamp":"2026-12-23T12:00:00Z"}"#,
            Some(1_798_024_744),
        ),
        (r#"{"type":"assistant","timestamp":"soon"}"#, None),
        (
            r#"{"written_at":"bad","timestamp":"2026-12-23T11:19:04Z"}"#,
            None,
        ),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.written_at(), expected, "{line}");
    }
}

#[test]
fn task_started_requires_an_id_and_a_kind() {
    for (line, expected) in [
        (
            r#"{"type":"system","subtype":"task_started","task_id":"a","task_type":"local_agent","description":"hunt"}"#,
            Some(("a", "local_agent", Some("hunt"))),
        ),
        (
            r#"{"type":"system","subtype":"task_started","task_id":"a","task_type":"local_bash"}"#,
            Some(("a", "local_bash", None)),
        ),
        (
            r#"{"type":"system","subtype":"task_started","task_id":"a"}"#,
            None,
        ),
        (
            r#"{"type":"system","subtype":"task_started","task_type":"local_agent"}"#,
            None,
        ),
        (
            r#"{"type":"system","subtype":"task_progress","task_id":"a","task_type":"local_agent"}"#,
            None,
        ),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.task_started(), expected, "{line}");
    }
}

#[test]
fn task_tool_use_id_names_the_starting_call() {
    for (line, expected) in [
        (
            r#"{"type":"system","subtype":"task_started","task_id":"a","tool_use_id":"toolu_1"}"#,
            Some("toolu_1"),
        ),
        (
            r#"{"type":"system","subtype":"task_started","task_id":"a","tool_use_id":1}"#,
            None,
        ),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.task_tool_use_id(), expected, "{line}");
    }
}

#[test]
fn task_finished_reads_the_final_state() {
    for (line, expected) in [
        (
            r#"{"type":"system","subtype":"task_notification","task_id":"a","status":"failed","summary":"limit"}"#,
            Some(("a", Some("failed"), Some("limit"))),
        ),
        (
            r#"{"type":"system","subtype":"task_notification","task_id":"a"}"#,
            Some(("a", None, None)),
        ),
        (
            r#"{"type":"system","subtype":"task_notification","status":"completed"}"#,
            None,
        ),
        (
            r#"{"type":"system","subtype":"task_started","task_id":"a"}"#,
            None,
        ),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.task_finished(), expected, "{line}");
    }
}

#[test]
fn turn_error_reads_failed_turns_only() {
    for (line, expected) in [
        (
            r#"{"type":"result","is_error":true,"result":"API Error: 502 dns lookup failed"}"#,
            Some("API Error: 502 dns lookup failed"),
        ),
        (
            r#"{"type":"turn.failed","error":{"code":"server_error","message":"overloaded"}}"#,
            Some("server_error overloaded"),
        ),
        (
            r#"{"type":"error","message":"stream closed"}"#,
            Some("stream closed"),
        ),
        (
            r#"{"type":"result","is_error":false,"result":"done"}"#,
            None,
        ),
        (r#"{"type":"result","result":"done"}"#, None),
        (r#"{"type":"result","is_error":true}"#, None),
        (r#"{"type":"assistant","error":"server_error"}"#, None),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.turn_error().as_deref(), expected, "{line}");
    }
}

#[test]
fn task_progress_reads_what_the_task_does_now() {
    for (line, expected) in [
        (
            r#"{"type":"system","subtype":"task_progress","task_id":"a","description":"Running ls"}"#,
            Some(("a", Some("Running ls"))),
        ),
        (
            r#"{"type":"system","subtype":"task_progress","task_id":"a"}"#,
            Some(("a", None)),
        ),
        (
            r#"{"type":"system","subtype":"task_progress","description":"Running ls"}"#,
            None,
        ),
        (
            r#"{"type":"system","subtype":"task_started","task_id":"a","description":"x"}"#,
            None,
        ),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.task_progress(), expected, "{line}");
    }
}

#[test]
fn assistant_model_skips_synthetic_and_malformed_models() {
    for (line, expected) in [
        (
            r#"{"type":"assistant","message":{"model":"m","content":[]}}"#,
            Some("m"),
        ),
        (
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[]}}"#,
            None,
        ),
        (
            r#"{"type":"assistant","message":{"model":7,"content":[]}}"#,
            None,
        ),
        (r#"{"type":"assistant","message":"m"}"#, None),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(event.assistant_model(), expected, "{line}");
    }
}
