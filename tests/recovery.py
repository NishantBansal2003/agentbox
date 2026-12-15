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


    def test_limit_wait_and_resume(self):
        # A manual stop and resume must honor the last recorded deadline.
        with patch.object(runner.time, "time", return_value=1000):
            code = self.turn("""echo '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1100}}'
echo '{"type":"result","is_error":true,"result":"failed"}'
exit 1""")
            self.assertEqual(code, runner.LIMITED)
            self.assertEqual(self.turn("exit 0"), runner.INCOMPLETE)
            self.assertEqual(self.waits, [100 + runner.RESET_MARGIN])

    def test_structured_errors(self):
        # Account and quota failures require different next steps.
        auth = """echo '{"type":"turn.failed","error":{"code":"invalid_api_key"}}'"""
        self.assertEqual(self.turn(auth, attempts=3), runner.LOGIN)
        self.assertEqual(self.turn("echo 'Not logged in' >&2; exit 1", attempts=3), runner.LOGIN)
        self.assertEqual(self.waits, [])
        with patch.object(runner.time, "time", return_value=1000):
            code = self.turn("""echo '{"type":"turn.failed","error":{"code":"usage_limit_reached","resets_at":1300}}'""", attempts=2)
            self.assertEqual(code, runner.LIMITED)
            self.assertEqual(self.waits, [300 + runner.RESET_MARGIN])

    def test_error_with_successful_exit(self):
        # A failed result takes precedence over the CLI's zero exit code.
        self.assertEqual(self.turn("""echo '{"type":"result","is_error":true}'"""), 1)

    def test_transcript_is_not_a_failure(self):
        # Project text and a successful summary can both quote errors.
        code = self.turn("""echo '{"type":"item.completed","text":"invalid API key"}'
echo '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning"}}'
echo '{"type":"result","is_error":false,"result":"usage limit"}'
echo 'too many requests' >&2""")
        self.assertEqual(code, runner.INCOMPLETE)

    def test_reset_fallback(self):
        # Never parse arbitrary numbers or reset timestamps in milliseconds.
        self.assertEqual(runner.reset_epoch("limit reached|1900000000"), 1900000000)
        self.assertIsNone(runner.reset_epoch("1900000000"))
        for reset in [None, 1000, "later", 1900000000000]:
            self.assertEqual(runner.deadline(reset, 1000), 1000 + runner.UNKNOWN_RESET)
        self.assertEqual(runner.deadline(1001, 1000), 1001 + runner.RESET_MARGIN)


if __name__ == "__main__":
    unittest.main()
