//! Interpret provider control events and failed-process diagnostics.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

/// Provider turn result used to decide whether and when to retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The provider completed a turn.
    Success,
    /// The provider or process failed.
    Failed,
    /// The runner reached the wall-clock limit for this turn.
    TimedOut,
    /// The user must sign in again.
    Login,
    /// Retry after this Unix timestamp.
    Limited(u64),
}

/// Extract a UUID from a session initialization event for later resume.
pub fn session(event: &Value) -> Option<Uuid> {
    let id = match event["type"].as_str()? {
        "thread.started" => &event["thread_id"],
        "system" if event["subtype"] == "init" => &event["session_id"],
        _ => return None,
    };
    id.as_str()?.parse().ok()
}

/// Convert provider timestamps to whole Unix seconds.
fn seconds(value: &Value) -> Option<u64> {
    Some(Duration::try_from_secs_f64(value.as_f64()?).ok()?.as_secs())
}

/// Use a future reset in Unix seconds, or fall back to a fixed wait.
fn deadline(reset: Option<u64>, now: u64) -> u64 {
    // Add slack for clock skew and bound the wait when the reset is unknown.
    const MARGIN: u64 = 120;
    const FALLBACK: u64 = 1800;
    match reset {
        Some(time) if time > now && u32::try_from(time).is_ok() => time + MARGIN,
        _ => now + FALLBACK,
    }
}

/// Detect login and quota failures in provider errors or the tail of stderr.
///
/// # Panics
///
/// Panics if the built-in reset timestamp expression is invalid.
pub fn classify(message: &str, reset: Option<&Value>, now: u64) -> Outcome {
    // Some providers embed the reset timestamp in the error message.
    static RESET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:limit reached\||resets_at[=: ]+)([0-9]{10})\b")
            .expect("the provider reset expression must compile")
    });
    // Match both provider error codes and human-readable messages.
    let text = message.to_ascii_lowercase().replace('_', " ");
    let contains = |phrases: &[&str]| phrases.iter().any(|phrase| text.contains(phrase));
    if contains(&[
        "authentication failed",
        "not logged in",
        "invalid api key",
        "please run /login",
        "token expired",
        "login expired",
        "login reached its time limit",
        "unauthorized",
        "login required",
    ]) {
        return Outcome::Login;
    }
    if contains(&[
        "usage limit",
        "rate limit",
        "quota exceeded",
        "hit your limit",
        "limit reached|",
        "too many requests",
        "out of extra usage",
    ]) {
        let time = match reset {
            None | Some(Value::Null) => RESET.captures(message).and_then(|m| m[1].parse().ok()),
            Some(value) => seconds(value),
        };
        return Outcome::Limited(deadline(time, now));
    }
    Outcome::Failed
}

/// Read a turn result from a control event. Ordinary transcript events yield
/// no outcome.
///
/// # Panics
///
/// Panics if the built-in reset timestamp expression is invalid.
pub fn decision(event: &Value, now: u64) -> Option<Outcome> {
    match event["type"].as_str()? {
        "rate_limit_event" => {
            let info = &event["rate_limit_info"];
            (info["status"] == "rejected")
                .then(|| Outcome::Limited(deadline(seconds(&info["resetsAt"]), now)))
        }
        "turn.completed" => Some(Outcome::Success),
        "result" if event["is_error"] != true => Some(Outcome::Success),
        "error" | "turn.failed" | "result" => {
            let error = event.get("error").filter(|v| !v.is_null()).unwrap_or(event);
            let message = format!(
                "{} {} {}",
                error["code"].as_str().unwrap_or_default(),
                error
                    .as_str()
                    .or_else(|| error["message"].as_str())
                    .unwrap_or_default(),
                event["result"].as_str().unwrap_or_default()
            );
            let reset = error.get("resets_at").or_else(|| event.get("resets_at"));
            Some(classify(&message, reset, now))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decision_requests_login_when_claude_session_expires() {
        let event = json!({"type":"result", "is_error":true, "result":"Login expired"});
        assert_eq!(decision(&event, 1000), Some(Outcome::Login));
    }

    #[test]
    fn classify_requests_login_when_claude_reaches_sign_in_time_limit() {
        assert_eq!(
            classify("Login reached its time limit", None, 1000),
            Outcome::Login
        );
    }
}
