//! Stream a single agent process and enforce its wall-clock budget.

use super::events::{self, LogEvent, Outcome, ProviderLine};
use rustix::process::{Pid, Signal, kill_process_group};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// Maximum stderr bytes retained for failure classification.
const TAIL: usize = 4096;

/// Run one process group. Drain both pipes concurrently and stop leftover
/// children.
/// Panics if a piped child has no pipes or a worker thread panics.
pub fn run_turn(
    provider_command: &mut Command,
    turn_timeout: Duration,
    unix_time_seconds: fn() -> u64,
    transcript_writer: &mut impl Write,
    diagnostics_writer: &mut (impl Write + Send),
    record_event: impl FnMut(&ProviderLine) -> io::Result<()>,
) -> io::Result<Outcome> {
    let mut child = provider_command
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            let program = provider_command.get_program().to_string_lossy();
            io::Error::new(e.kind(), format!("cannot start {program}: {e}"))
        })?;
    let group = Pid::from_child(&child);
    let stdout = child.stdout.take().expect("agent stdout was piped");
    let stderr = child.stderr.take().expect("agent stderr was piped");
    thread::scope(|scope| {
        let stderr_worker = scope.spawn(move || forward_stderr(stderr, diagnostics_writer));
        let (cancel, timer) = mpsc::channel::<()>();
        let watchdog = scope.spawn(move || {
            let timed_out =
                timer.recv_timeout(turn_timeout) == Err(mpsc::RecvTimeoutError::Timeout);
            if timed_out {
                let _ = kill_process_group(group, Signal::KILL);
            }
            timed_out
        });
        let stream_result =
            forward_provider_events(stdout, transcript_writer, unix_time_seconds, record_event);
        if stream_result.is_err() {
            // With stdout no longer drained, the child may block on a write.
            let _ = kill_process_group(group, Signal::KILL);
        }
        let wait_result = child.wait();
        let _ = cancel.send(());
        // Descendants can hold stderr open after the main child exits.
        let _ = kill_process_group(group, Signal::KILL);
        let stderr_tail = stderr_worker
            .join()
            .expect("diagnostic reader must not panic")?;
        let exit_status = wait_result?;
        let timed_out = watchdog.join().expect("watchdog must not panic");
        match stream_result? {
            Some(special @ (Outcome::Login | Outcome::Limited(_))) => Ok(special),
            _ if timed_out => Ok(Outcome::TimedOut),
            outcome if outcome == Some(Outcome::Failed) || !exit_status.success() => {
                Ok(events::classify_stderr(
                    &String::from_utf8_lossy(&stderr_tail),
                    unix_time_seconds(),
                ))
            }
            _ => Ok(Outcome::Success),
        }
    })
}

/// Forward diagnostics, retaining only the tail for failure classification.
fn forward_stderr(mut reader: impl Read, writer: &mut impl Write) -> io::Result<Vec<u8>> {
    let mut tail = Vec::with_capacity(TAIL);
    let mut read_buffer = [0; TAIL];
    loop {
        let count = reader.read(&mut read_buffer)?;
        if count == 0 {
            return Ok(tail);
        }
        writer.write_all(&read_buffer[..count])?;
        // Discard old bytes before appending so long lines stay bounded.
        tail.drain(..(tail.len() + count).saturating_sub(TAIL));
        tail.extend_from_slice(&read_buffer[..count]);
    }
}

/// Forward every line and use valid JSON events to update recovery state.
fn forward_provider_events(
    reader: impl Read,
    writer: &mut impl Write,
    unix_time_seconds: fn() -> u64,
    mut record_event: impl FnMut(&ProviderLine) -> io::Result<()>,
) -> io::Result<Option<Outcome>> {
    let mut reader = BufReader::new(reader);
    let mut log_line = Vec::new();
    let mut outcome = None;
    while reader.read_until(b'\n', &mut log_line)? != 0 {
        writer.write_all(&log_line)?;
        writer.flush()?;
        let parsed_event = LogEvent::parse(&log_line);
        log_line.clear();
        let Some(LogEvent::Provider(log_event)) = parsed_event else {
            continue;
        };
        record_event(&log_event)?;
        let Some(event_outcome) = log_event.turn_outcome(unix_time_seconds()) else {
            continue;
        };
        // A generic failure never replaces an earlier decision. Claude reports
        // a quota rejection with its reset time before a result message that
        // may name no time, so a later quota outcome keeps the first one. A
        // later success still wins over a transient quota error.
        if !matches!(
            (outcome, event_outcome),
            (Some(_), Outcome::Failed) | (Some(Outcome::Limited(_)), Outcome::Limited(_))
        ) {
            outcome = Some(event_outcome);
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_stderr_partial_last_chunk() {
        let mut input = vec![b'x'; TAIL];
        input.extend_from_slice(b"end");
        let mut output = Vec::new();
        let tail = forward_stderr(input.as_slice(), &mut output).unwrap();
        assert_eq!(output, input);
        assert_eq!(tail, input[3..]);
    }

    #[test]
    fn forward_stderr_propagates_write_failures() {
        let error = forward_stderr(b"diagnostic".as_slice(), &mut io::Cursor::new([])).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }

    #[test]
    fn forward_provider_events_requires_a_successful_flush_before_recording() {
        let mut output = io::BufWriter::new(io::Cursor::new([]));
        let error = forward_provider_events(
            b"{\"type\":\"turn.completed\"}\n".as_slice(),
            &mut output,
            || 0,
            |_| panic!("unflushed event"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }

    #[test]
    fn forward_provider_events_stops_on_checkpoint_failure() {
        let first = "{\"type\":\"thread.started\"}\n";
        let input = format!("{first}{{\"type\":\"turn.completed\"}}\n");
        let mut output = Vec::new();
        let error = forward_provider_events(
            input.as_bytes(),
            &mut output,
            || 0,
            |_| Err(io::Error::other("checkpoint failed")),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "checkpoint failed");
        assert_eq!(output, first.as_bytes());
    }

    #[test]
    fn forward_provider_events_recognizes_event_after_malformed_line() {
        let input = b"not JSON\n{\"type\":\"turn.completed\"}\n";
        let outcome =
            forward_provider_events(input.as_slice(), &mut io::sink(), || 0, |_| Ok(())).unwrap();
        assert_eq!(outcome, Some(Outcome::Success));
    }

    #[test]
    fn forward_provider_events_keeps_reported_reset_after_limit_result() {
        let input = concat!(
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1000}}"#,
            "\n",
            r#"{"type":"result","is_error":true,"result":"You've hit your limit · resets 5am"}"#,
            "\n",
        );
        let outcome =
            forward_provider_events(input.as_bytes(), &mut io::sink(), || 100, |_| Ok(())).unwrap();
        assert_eq!(outcome, Some(Outcome::Limited(1120)));
    }

    #[test]
    fn forward_provider_events_keeps_specific_cause_after_generic_failure() {
        for (message, expected) in [
            ("login required", Outcome::Login),
            ("rate limit", Outcome::Limited(1900)),
        ] {
            let input = format!(
                "{{\"type\":\"error\",\"message\":\"{message}\"}}\n{{\"type\":\"turn.failed\"}}\n"
            );
            let outcome =
                forward_provider_events(input.as_bytes(), &mut io::sink(), || 100, |_| Ok(()))
                    .unwrap();
            assert_eq!(outcome, Some(expected), "{message}");
        }
    }

    #[test]
    fn forward_provider_events_success_after_transient_limit() {
        let input = concat!(
            r#"{"type":"error","message":"Reconnecting... rate limit reached"}"#,
            "\n",
            r#"{"type":"turn.completed"}"#,
            "\n",
        );
        let outcome =
            forward_provider_events(input.as_bytes(), &mut io::sink(), || 100, |_| Ok(())).unwrap();
        assert_eq!(outcome, Some(Outcome::Success));
    }
}
