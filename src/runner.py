"""Supervise one CLI at a time inside the job container."""

import json
import os
from pathlib import Path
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


def invoke(args, prompt, timeout, state, checkpoint):
    """Stream events without buffering an entire session or blocking on stderr."""
    with prompt.open("rb") as stdin, subprocess.Popen(
        args, stdin=stdin, stdout=subprocess.PIPE, start_new_session=True
    ) as proc:
        timer = threading.Timer(timeout, stop_group, args=(proc.pid,))
        timer.start()
        try:
            for line in proc.stdout:
                sys.stdout.buffer.write(line)
                sys.stdout.buffer.flush()
                session = session_id(read_event(line))
                if session and session != state.get("session"):
                    state["session"] = session
                    save(checkpoint, state)
            return proc.wait()
        finally:
            timer.cancel()
            stop_group(proc.pid)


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
        previous = state.get("session") if resume else None
        before = progress(out)
        started = time.monotonic()
        emit("running", turn=turn, agent=args[0])
        code = invoke(command(args, previous), prompt, timeout, state, checkpoint)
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
