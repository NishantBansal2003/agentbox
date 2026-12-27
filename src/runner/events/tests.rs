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
fn parse_preserves_supervisor_lines_and_health_names() {
    for line in [
        r#"{"agentbox":"running","agent":"codex","turn":1,"turns":2}"#,
        r#"{"agentbox":"turn_failed","turn":1}"#,
        r#"{"agentbox":"turn_timeout","turn":2}"#,
        r#"{"agentbox":"stalled","until":3}"#,
        r#"{"agentbox":"waiting_for_limit","until":4}"#,
        r#"{"agentbox":"continuing","until":5}"#,
        r#"{"agentbox":"retry","until":6}"#,
        r#"{"agentbox":"login_required"}"#,
        r#"{"agentbox":"done"}"#,
    ] {
        let Some(LogEvent::Supervisor(event)) = LogEvent::parse(line.as_bytes()) else {
            panic!("{line}")
        };
        assert_eq!(serde_json::to_string(&event).unwrap(), line);
        assert!(
            line.starts_with(&format!(r#"{{"agentbox":"{event}""#)),
            "{line}"
        );
    }
}

#[test]
fn turn_outcome_requests_login_when_claude_session_expires() {
    let event: ProviderLine =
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
        let event = record(line);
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
            1320,
        ),
        (
            r#"{"type":"error","error":{"message":"limit reached|1900000000","resets_at":false},"resets_at":1200}"#,
            1320,
        ),
    ] {
        let event = record(line);
        assert_eq!(
            event.turn_outcome(NOW),
            Some(Outcome::Limited(expected)),
            "{line}"
        );
    }
}

#[test]
fn turn_outcome_ignores_malformed_optional_fields() {
    for (line, expected) in [
        (
            r#"{"type":"result","is_error":"yes","result":{},"timestamp":1,"written_at":"bad"}"#,
            Outcome::Success,
        ),
        (
            r#"{"type":"turn.failed","error":{"message":4,"code":false}}"#,
            Outcome::Failed,
        ),
        (
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1200,"unifiedWindows":"bad"}}"#,
            Outcome::Limited(1320),
        ),
        (
            r#"{"type":"error","code":"unauthorized","error":true}"#,
            Outcome::Login,
        ),
        (
            r#"{"type":"error","message":"limit reached|1900000000","error":1,"resets_at":false}"#,
            Outcome::Limited(1_900_000_120),
        ),
        (
            r#"{"type":"result","written_at":"bad","timestamp":"bad","is_error":true,"result":"login expired"}"#,
            Outcome::Login,
        ),
    ] {
        assert_eq!(record(line).turn_outcome(1000), Some(expected), "{line}");
    }
}

#[test]
fn parse_recognizes_provider_activity() {
    for (line, expected) in [
        (r#"{"type":"new.provider.event"}"#, true),
        (r#"{"type":"system"}"#, true),
        (r#"{"type":"system","subtype":"new"}"#, true),
        (r#"{"ignored":true}"#, false),
        (r#"{"type":{"error":null}}"#, false),
        (r#"{"type":null}"#, false),
        (r#"{"type":""}"#, true),
    ] {
        let event = LogEvent::parse(line.as_bytes()).unwrap();
        assert_eq!(matches!(event, LogEvent::Provider(_)), expected, "{line}");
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
fn command_prefers_the_command_then_target_then_description() {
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
        let ProviderEvent::Assistant(message) = provider(&line) else {
            panic!("{line}")
        };
        let call = message.first().unwrap();
        assert_eq!(call.command(), expected, "{input}");
        assert_eq!(call.id.text(), Some("toolu_1"), "{input}");
    }
}

#[test]
fn failures_reads_failed_results_only() {
    let line = r#"{"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"a","is_error":true,"content":"boom"},
        {"type":"tool_result","tool_use_id":"b","is_error":false,"content":"fine"},
        {"type":"tool_result","tool_use_id":"c","is_error":true,"content":[{"type":"text","text":"one"},{"type":"image"},{"type":"text","text":"two"}]},
        {"type":"tool_result","tool_use_id":"d","is_error":true},
        {"type":"tool_result","is_error":true,"content":"no id"},
        {"type":"text","tool_use_id":"e","is_error":true,"content":"not a result"},
        7
    ]}}"#;
    let ProviderEvent::User(message) = provider(line) else {
        panic!()
    };
    assert_eq!(
        message
            .failures()
            .filter_map(|r| Some((r.tool_use_id.text()?, r.output())))
            .collect::<Vec<_>>(),
        [
            ("a", "boom".to_owned()),
            ("c", "one\ntwo".to_owned()),
            ("d", String::new())
        ]
    );
}

#[test]
fn failures_ignores_messages_without_content_blocks() {
    for line in [r#"{"type":"user","message":"text"}"#, r#"{"type":"user"}"#] {
        let ProviderEvent::User(message) = provider(line) else {
            panic!("{line}")
        };
        assert!(message.failures().next().is_none(), "{line}");
    }
}

#[test]
fn written_at_reads_rfc_3339_times() {
    for (time, expected) in [
        (r#""2026-12-23T11:19:04.789Z""#, Some(1_798_024_744)),
        (r#""2026-12-23T16:49:04+05:30""#, Some(1_798_024_744)),
        (r#""1969-12-31T23:59:59Z""#, None),
        (r#""2026-12-23 11:19:04""#, None),
        (r#""2016-12-31T23:59:60Z""#, Some(1_483_228_799)),
        ("1798024744", None),
    ] {
        let line = format!(r#"{{"type":"system","written_at":{time}}}"#);
        let event = record(&line);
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
            r#"{"type":"system","written_at":"bad","timestamp":"2026-12-23T11:19:04Z"}"#,
            None,
        ),
    ] {
        let event = record(line);
        assert_eq!(event.written_at(), expected, "{line}");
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
        let event = record(line);
        assert_eq!(event.turn_error().as_deref(), expected, "{line}");
    }
}

#[test]
fn model_skips_synthetic_and_malformed_models() {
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
        let ProviderEvent::Assistant(message) = provider(line) else {
            panic!("{line}")
        };
        assert_eq!(message.model(), expected, "{line}");
    }
}

fn provider(line: &str) -> ProviderEvent {
    record(line).event
}

fn record(line: &str) -> ProviderLine {
    let Some(LogEvent::Provider(provider)) = LogEvent::parse(line.as_bytes()) else {
        panic!("{line}")
    };
    provider
}
