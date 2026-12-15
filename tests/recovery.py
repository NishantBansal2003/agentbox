"""Exercise the embedded container supervisor with offline CLI fixtures."""

import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
import runner

SESSION = "b0043530-ee60-4cd2-9d06-871d2be1b637"


class Recovery(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / "out"
        self.prompt = self.root / "prompt"
        self.prompt.write_text("literal $HOME")
        self.waits = []
        env = patch.dict(os.environ, {
            "HOME": str(self.root / "home"),
            "PATH": str(self.root) + os.pathsep + os.environ["PATH"],
            "AGENTBOX_OUT": str(self.out),
        })
        env.start()
        self.addCleanup(env.stop)

    def turn(self, body, attempts=1, resume=True, timeout=5):
        cli = self.root / "claude"
        cli.write_text("#!/bin/sh\nset -eu\n" + body)
        cli.chmod(0o700)
        return runner.run(["claude", "-p"], self.prompt, self.out,
                          attempts, timeout, resume, self.waits.append)

    def test_continue_and_resume(self):
        # A second invocation must recover exactly the session reported by the first.
        self.assertEqual(self.turn(f"""
test "$(cat)" = 'literal $HOME'
echo '{{"type":"system","subtype":"init","session_id":"{SESSION}"}}'
"""), runner.INCOMPLETE)
        self.assertEqual(self.turn('test "$#" = 1', resume=False), runner.INCOMPLETE)
        self.assertEqual(self.turn(f'test "$3" = {SESSION}\ntouch "$AGENTBOX_OUT/DONE"'), 0)
        self.assertEqual(self.turn("exit 9"), 0)

    def test_codex_resume(self):
        # Only a valid session identifier from a start event is eligible.
        event = {"type": "thread.started", "thread_id": SESSION}
        self.assertEqual(runner.command(["codex"], runner.session_id(event)),
                         ["codex", "exec", "resume", "--json", SESSION, "-"])
        self.assertIsNone(runner.session_id(dict(event, thread_id="--help")))
        self.assertIsNone(runner.session_id(dict(event, type="item.completed")))

    def test_error_backoff(self):
        # Repeated crashes must stop at the invocation budget.
        self.assertEqual(self.turn("exit 9", attempts=8), 1)
        self.assertEqual(self.waits, [60, 120, 240, 480, 960, 1800, 1800])

    def test_stall(self):
        # Repeated quick returns without a progress update get a longer pause.
        self.assertEqual(self.turn("echo text", attempts=4), runner.INCOMPLETE)
        self.assertEqual(self.waits, [10, 10, 1800])

    def test_progress(self):
        # A progress update clears a fast-exit streak.
        self.assertEqual(self.turn('touch "$AGENTBOX_OUT/PROGRESS.md"', attempts=4),
                         runner.INCOMPLETE)
        self.assertEqual(self.waits, [10, 10, 10])

    def test_timeout(self):
        # A hung child may hold stdout open after the parent dies.
        self.assertEqual(self.turn("sleep 30", timeout=0.05), 1)


if __name__ == "__main__":
    unittest.main()
