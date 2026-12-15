"""Supervise one CLI at a time inside the job container."""

import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import threading
import time
import uuid

# A short pause keeps successive successful turns from spinning.
TURN_DELAY = 10
# Failed invocations wait one minute, doubling up to half an hour.
ERROR_DELAY = 60
MAX_DELAY = 1800
# Pause repeated short turns that leave the progress file unchanged.
FAST_SECONDS = 120
FAST_LIMIT = 3
INCOMPLETE = 75


def emit(phase, **fields):
    print(json.dumps(dict(agentbox=phase, **fields)), flush=True)


def read_event(line):
    try:
        event = json.loads(line)
    except (ValueError, RecursionError):
        return {}
    return event if isinstance(event, dict) else {}


def session_id(event):
    if event.get("type") == "thread.started":
        value = event.get("thread_id")
    elif event.get("type") == "system" and event.get("subtype") == "init":
        value = event.get("session_id")
    else:
        return None
    return valid_id(value)


def valid_id(value):
    try:
        return str(uuid.UUID(str(value)))
    except ValueError:
        return None


def command(args, session):
    if not session:
        return args
    if args[0] == "claude":
        return [*args, "--resume", session]
    return ["codex", "exec", "resume", "--json", session, "-"]


def save(path, data):
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as tmp:
        json.dump(data, tmp)
    os.replace(tmp.name, path)


def stop_group(pid):
    try:
        os.killpg(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


# Wait for a clock-skew margin or use a conservative fallback if no reset is given.
RESET_MARGIN = 120
UNKNOWN_RESET = 1800
# Keep only a bounded tail of CLI diagnostics for failure classification.
DIAGNOSTIC_BYTES = 4096
LIMITED = 76
LOGIN = 77


def result(event, now):
    """Only provider control events can change retry policy."""
    kind = event.get("type")
    if kind == "rate_limit_event":
        info = event.get("rate_limit_info")
        if isinstance(info, dict) and info.get("status") == "rejected":
            return LIMITED, deadline(info.get("resetsAt"), now)
        return None
    if kind == "turn.completed" or (kind == "result" and not event.get("is_error")):
        return 0, None
    if kind not in ("error", "turn.failed", "result"):
        return None
    error = event.get("error") or event
    if not isinstance(error, dict):
        error = {"message": error}
    message = f"{error.get('code', '')} {error.get('message', '')} {event.get('result', '')}"
    info = classify(message)
    if info == LIMITED:
        reset = error.get("resets_at", event.get("resets_at"))
        return LIMITED, deadline(reset or reset_epoch(message), now)
    return info, None


def classify(message):
    text = message.lower().replace("_", " ")
    if any(s in text for s in ("authentication failed", "not logged in", "invalid api key",
                               "please run /login", "token expired", "unauthorized", "login required")):
        return LOGIN
    if any(s in text for s in ("usage limit", "rate limit", "quota exceeded", "hit your limit", "limit reached|",
                               "too many requests", "out of extra usage")):
        return LIMITED
    return 1


def reset_epoch(text):
    match = re.search(r"(?:limit reached\||resets_at[=: ]+)([0-9]{10})\b", text, re.I)
    return int(match[1]) if match else None


def deadline(reset, now):
    if type(reset) in (int, float) and now < reset < 2**32:
        return int(reset) + RESET_MARGIN
    return int(now) + UNKNOWN_RESET


def diagnostics(stream, tail):
    for chunk in iter(lambda: stream.read1(DIAGNOSTIC_BYTES), b""):
        sys.stderr.buffer.write(chunk)
        sys.stderr.buffer.flush()
        tail.extend(chunk)
        del tail[:-DIAGNOSTIC_BYTES]


def wait_for_reset(state, checkpoint, sleep):
    until = state.pop("reset", None)
    if type(until) is int and 0 < until < 2**32:
        delay = until - time.time()
        if delay > 0:
            emit("waiting_for_limit", until=until)
            sleep(delay)
        save(checkpoint, state)


def invoke(args, prompt, timeout, state, checkpoint):
    """Stream events without buffering an entire session or blocking on stderr."""
    with prompt.open("rb") as stdin, subprocess.Popen(
        args, stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True
    ) as proc:
        tail = bytearray()
        stderr = threading.Thread(target=diagnostics, args=(proc.stderr, tail))
        stderr.start()
        outcome = None
        timer = threading.Timer(timeout, stop_group, args=(proc.pid,))
        timer.start()
        try:
            for line in proc.stdout:
                sys.stdout.buffer.write(line)
                sys.stdout.buffer.flush()
                event = read_event(line)
                decision = result(event, time.time())
                if decision and (decision[0] != 1 or not outcome):
                    outcome = decision
                session = session_id(event)
                if session and session != state.get("session"):
                    state["session"] = session
                    save(checkpoint, state)
            code = proc.wait()
        finally:
            timer.cancel()
            stop_group(proc.pid)
            stderr.join()
    if outcome and outcome[0] in (LOGIN, LIMITED):
        return outcome
    if code or (outcome and outcome[0]):
        message = tail.decode(errors="replace")
        failure = classify(message)
        return failure, deadline(reset_epoch(message), time.time()) if failure == LIMITED else None
    return 0, None


def progress(out):
    try:
        return (out / "PROGRESS.md").stat().st_mtime_ns
    except FileNotFoundError:
        return None


def run(args, prompt, out, attempts, timeout, resume, sleep=time.sleep):
    """The invocation budget starts over after a manual resume."""
    out.mkdir(parents=True, exist_ok=True)
    Path.home().mkdir(parents=True, exist_ok=True)
    checkpoint = out.parent / ("." + args[0] + "-state.json")
    state = read_event(checkpoint.read_bytes()) if checkpoint.exists() else {}
    failures = fast = 0
    for turn in range(1, attempts + 1):
        if (out / "DONE").is_file():
            return 0
        wait_for_reset(state, checkpoint, sleep)
        previous = valid_id(state.get("session")) if resume else None
        before = progress(out)
        started = time.monotonic()
        emit("running", turn=turn, agent=args[0])
        code, reset = invoke(command(args, previous), prompt, timeout, state, checkpoint)
        if code == LOGIN:
            emit("login_required")
            return LOGIN
        if code == LIMITED:
            state["reset"] = reset
            save(checkpoint, state)
            if turn == attempts:
                emit("limited", until=reset)
                return LIMITED
            continue
        if not code and (out / "DONE").is_file():
            emit("done")
            return 0
        if turn == attempts:
            return 1 if code else INCOMPLETE
        if code:
            delay = min(ERROR_DELAY * 2 ** min(failures, 5), MAX_DELAY)
            failures += 1
            fast = 0
            phase = "retry"
        else:
            failures = 0
            short = time.monotonic() - started < FAST_SECONDS
            fast = fast + 1 if short and before == progress(out) else 0
            phase = "stalled" if fast >= FAST_LIMIT else "continuing"
            delay = MAX_DELAY if fast >= FAST_LIMIT else TURN_DELAY
        emit(phase, until=int(time.time()) + delay)
        sleep(delay)
    return INCOMPLETE


if __name__ == "__main__":
    attempts, timeout, resume, *args = sys.argv[1:]
    sys.exit(run(args, Path("/PROMPT.md"), Path(os.environ["AGENTBOX_OUT"]),
                 int(attempts), int(timeout), resume == "resume"))
