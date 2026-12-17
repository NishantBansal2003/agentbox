//! Stream a single agent process and enforce its wall-clock budget.

use super::events::{self, Outcome};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// Maximum stderr bytes retained for failure classification.
const TAIL: usize = 4096;

/// Forward diagnostics, retaining only the tail for failure classification.
///
/// # Errors
///
/// Returns an error if either stream fails.
fn diagnostics(mut reader: impl Read, writer: &mut impl Write) -> io::Result<Vec<u8>> {
    let mut tail = Vec::with_capacity(TAIL);
    let mut buf = [0; TAIL];
    loop {
        let count = reader.read(&mut buf)?;
        if count == 0 {
            return Ok(tail);
        }
        writer.write_all(&buf[..count])?;
        // Discard old bytes before appending so long lines stay bounded.
        tail.drain(..(tail.len() + count).saturating_sub(TAIL));
        tail.extend_from_slice(&buf[..count]);
    }
}

/// Forward every line and use valid JSON events to update recovery state.
///
/// # Errors
///
/// Returns an error on a stream or checkpoint failure.
fn stream(
    reader: impl Read,
    writer: &mut impl Write,
    now: fn() -> u64,
    mut observe: impl FnMut(&Value) -> io::Result<()>,
) -> io::Result<Option<Outcome>> {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut outcome = None;
    while reader.read_until(b'\n', &mut line)? != 0 {
        writer.write_all(&line)?;
        writer.flush()?;
        let event = serde_json::from_slice(&line);
        line.clear();
        let Ok(event) = event else {
            continue;
        };
        observe(&event)?;
        // Keep an earlier provider decision when a generic failure follows it.
        if let Some(next) = events::decision(&event, now())
            && (next != Outcome::Failed || outcome.is_none())
        {
            outcome = Some(next);
        }
    }
    Ok(outcome)
}

/// Run one process group. Drain both pipes concurrently and stop leftover
/// children.
///
/// # Errors
///
/// Returns an error if launch, streaming, checkpointing or waiting fails.
///
/// # Panics
///
/// Panics if a piped child has no pipes or a worker thread panics.
pub fn invoke(
    command: &mut Command,
    timeout: Duration,
    now: fn() -> u64,
    output: &mut impl Write,
    errors: &mut (impl Write + Send),
    observe: impl FnMut(&Value) -> io::Result<()>,
) -> io::Result<Outcome> {
    let mut child = command
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let group = Pid::from_child(&child);
    let stdout = child.stdout.take().expect("agent stdout was piped");
    let stderr = child.stderr.take().expect("agent stderr was piped");
    thread::scope(|scope| {
        let tail = scope.spawn(move || diagnostics(stderr, errors));
        let (cancel, timer) = mpsc::channel::<()>();
        let watchdog = scope.spawn(move || {
            let timed_out = timer.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout);
            if timed_out {
                let _ = kill_process_group(group, Signal::KILL);
            }
            timed_out
        });
        let result = stream(stdout, output, now, observe);
        if result.is_err() {
            // With stdout no longer drained, the child may block on a write.
            let _ = kill_process_group(group, Signal::KILL);
        }
        let status = child.wait();
        let _ = cancel.send(());
        // Descendants can hold stderr open after the main child exits.
        let _ = kill_process_group(group, Signal::KILL);
        let tail = tail.join().expect("diagnostic reader must not panic")?;
        let status = status?;
        let timed_out = watchdog.join().expect("watchdog must not panic");
        match result? {
            Some(special @ (Outcome::Login | Outcome::Limited(_))) => Ok(special),
            _ if timed_out => Ok(Outcome::TimedOut),
            outcome if outcome == Some(Outcome::Failed) || !status.success() => Ok(
                events::classify(&String::from_utf8_lossy(&tail), None, now()),
            ),
            _ => Ok(Outcome::Success),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_partial_last_chunk() {
        let mut input = vec![b'x'; TAIL];
        input.extend_from_slice(b"end");
        let mut output = Vec::new();
        let tail = diagnostics(input.as_slice(), &mut output).unwrap();
        assert_eq!(output, input);
        assert_eq!(tail, input[3..]);
    }

    #[test]
    fn stream_recognizes_event_after_malformed_line() {
        let input = b"not JSON\n{\"type\":\"turn.completed\"}\n";
        let outcome = stream(input.as_slice(), &mut io::sink(), || 0, |_| Ok(())).unwrap();
        assert_eq!(outcome, Some(Outcome::Success));
    }
}
