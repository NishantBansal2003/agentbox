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
