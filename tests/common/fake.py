#!/usr/bin/python3 -I
"""Play one queued response and record the actual process boundary."""
import fcntl
import json
import os
from pathlib import Path
import signal
import sys
import time

WORKER_TIMEOUT = 5
WATCHDOG_FALLBACK = 10  # Longer than the supervisor test allows.

program = Path(sys.argv[0])
root = program.parent.parent
args = sys.argv[1:]
with (root / "calls").open("a+") as log:
    fcntl.flock(log, fcntl.LOCK_EX)
    log.seek(0)
    index = sum(1 for line in log)
    env = dict(os.environ)
    env.pop("LC_CTYPE", None)  # Python can set this during initialization.
    call = dict(program=program.name, argv=args, cwd=os.getcwd(), env=env,
                stdin=list(sys.stdin.buffer.read()))
    print(json.dumps(call), file=log, flush=True)
    step = json.loads((root / f"step-{index}").read_text())
    assert program.name == step["program"], (program.name, step["program"])

action = step["action"]
if program.name == "node":
    assert not any(os.path.realpath(fd).endswith(".lock")
                   for fd in Path("/proc/self/fd").iterdir())
    request = json.loads(args[4])
    if disk := request.get("disk"):
        with Path(disk).with_suffix(".lock").open() as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pass
            else:
                raise AssertionError("disk unlocked during launch")
if action == "worker":
    assert request["background"]["control"] and request["disk"]
    assert "__supervise" in request["command"][2]
    marker = Path(request["background"]["stop_marker"])
    print("fixture started", flush=True)
    deadline = time.monotonic() + WORKER_TIMEOUT
    while not marker.exists():
        assert time.monotonic() < deadline and root.exists(), "worker never stopped"
        time.sleep(0.01)
    print("fixture stopped")
elif action == "request":
    print(args[4], end="")
elif action == "signal":
    os.kill(os.getpid(), signal.SIGTERM)
elif action == "options":
    for i, arg in enumerate(args):
        if arg.startswith(("--model=", "--effort=")):
            print(arg, file=sys.stderr)
        elif arg.startswith("model_reasoning_effort="):
            print(args[i-1], arg, file=sys.stderr)
elif action == "note":
    print(*args[:2], sep="\n", file=sys.stderr)
elif action == "resume":
    print(" ".join(args[args.index("--resume"):] if "--resume" in args else []),
          file=sys.stderr)
    Path(os.environ["AGENTBOX_OUT"], "DONE").touch()
elif action == "timeout":
    signal.alarm(WATCHDOG_FALLBACK)
    signal.pause()
else:
    assert action == "output", action
sys.stdout.buffer.write(bytes(step["stdout"]))
sys.stderr.buffer.write(bytes(step["stderr"]))
sys.exit(step["code"])
