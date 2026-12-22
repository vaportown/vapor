# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise the provider's session-only callback with a synthetic terminal client."""
import json
import os
from pathlib import Path
import runpy
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, call, patch

PROBE = Path(__file__).with_name("agy_login.py")
PROBE_API = runpy.run_path(str(PROBE))
FAKE = """#!/usr/bin/env python3
import json, signal, subprocess, sys, time
from pathlib import Path
assert sys.argv[1] == '--settings' and len(sys.argv) == 3
assert Path.cwd().name.startswith('vapor-agy-')
assert sys.stdin.isatty() and sys.stdout.isatty()

# The CLI takes more than a second to save its state after SIGTERM.
def finish(*_):
    time.sleep(1.25)
    Path(__file__).with_name("closed").touch()
    sys.exit(0)
signal.signal(signal.SIGTERM, finish)
cmd = json.loads(sys.argv[2])['statusLine']['command']
frame = dict(email='builder@example.org', plan_tier='Google AI Ultra', quota={'a':{}}, unrelated='private')
subprocess.run(cmd, shell=True, input=json.dumps(frame), text=True, check=True)
time.sleep(30)
"""

class StatusLine(unittest.TestCase):
    def test_authentication_and_quota_are_required_in_one_frame(self):
        # Check each rejection before another frame could overwrite its result.
        # Only the valid callback needs to start inside the PTY's eight seconds.
        for frame in (dict(email="untrusted@example.com"), dict(quota={"a": {}}),
                      dict(email="bad\nname@example.org", quota={"a": {}})):
            with self.subTest(frame=frame), tempfile.TemporaryDirectory() as directory:
                target = Path(directory) / "login"
                output = subprocess.check_output(
                    [sys.executable, "-I", "-c", PROBE_API["CALLBACK"], str(target)],
                    input=json.dumps(frame).encode(), timeout=12)
                self.assertEqual(output, b"")
                self.assertFalse(target.exists())

    def test_allows_native_session_to_finish_after_its_last_frame(self):
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "fake agy"
            marker = Path(directory) / "closed"
            binary.write_text(FAKE)
            binary.chmod(0o700)
            output = subprocess.check_output([sys.executable, "-I", str(PROBE), str(binary)], timeout=12)
            self.assertEqual(json.loads(output), {"email": "builder@example.org", "plan": "Google AI Ultra"})
            self.assertTrue(marker.exists(), "the provider must finish its shutdown")

    def test_denied_kill_can_race_normal_exit(self):
        self.check_denied_kill(child_exits=True)

    def test_still_running_child_reports_a_distinct_error(self):
        self.check_denied_kill(child_exits=False)

    def test_denied_terminate_is_never_escalated(self):
        child = Mock(pid=100)
        child.poll.return_value = None
        child.wait.side_effect = [subprocess.TimeoutExpired("fake agy", 1), 0]
        with patch("os.killpg", side_effect=PermissionError()) as send:
            PROBE_API["close_session"](child, os.open(os.devnull, os.O_RDONLY))
            send.assert_called_once_with(100, signal.SIGTERM)

    def check_denied_kill(self, child_exits):
        child = Mock(pid=100)
        child.poll.return_value = None
        master = os.open(os.devnull, os.O_RDONLY)
        timeouts = []

        def wait(*, timeout):
            self.assertGreater(timeout, 0)
            timeouts.append(timeout)
            if len(timeouts) > 1:
                with self.assertRaises(OSError):
                    os.fstat(master)
            if len(timeouts) == 3 and child_exits:
                return 0
            raise subprocess.TimeoutExpired("fake agy", timeout)

        child.wait.side_effect = wait
        try:
            with patch("os.killpg", side_effect=[None, PermissionError()]) as send:
                if child_exits:
                    PROBE_API["close_session"](child, master)
                else:
                    with self.assertRaises(PROBE_API["SessionStillRunning"]):
                        PROBE_API["close_session"](child, master)
                self.assertEqual(send.call_args_list, [call(100, signal.SIGTERM), call(100, signal.SIGKILL)])
                self.assertEqual(len(timeouts), 3)
        finally:
            try:
                os.close(master)
            except OSError:
                pass

if __name__ == "__main__":
    unittest.main()
