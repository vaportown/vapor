# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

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
    def test_isolated_login_keeps_proxy_routes_and_exclusions_only(self):
        keys = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "fake agy"
            routes = {key: f"http://proxy.invalid:{8100+i}" for i, key in enumerate(keys[:3])}
            routes["NO_PROXY"] = "localhost,.example.org"
            routes.update({k.lower(): v + (",local.test" if k == "NO_PROXY" else "/") for k, v in routes.items()})
            check = f"""
import os
Path(__file__).with_name("started").touch()
missing = [k for k, v in {routes!r}.items() if os.environ.get(k) != v]
Path(__file__).with_name("missing").write_text(",".join(missing))
assert not missing
assert "UNRELATED" not in os.environ and "GEMINI_API_KEY" not in os.environ
assert not any(v in arg for arg in sys.argv for v in {list(routes.values())!r})
"""
            binary.write_text(FAKE.replace("# The CLI takes", check + "\n# The CLI takes")
                              .replace("time.sleep(1.25)", "pass"))
            binary.chmod(0o700)
            result = subprocess.run([sys.executable, "-I", str(PROBE), str(binary)],
                                    env=dict(routes, HOME=directory, PATH=os.defpath,
                                             UNRELATED="example", GEMINI_API_KEY="fixture"),
                                    capture_output=True, timeout=12)
            self.assertEqual(result.returncode, 0)
            self.assertTrue((Path(directory) / "started").exists())
            self.assertEqual((Path(directory) / "missing").read_text(), "")
            self.assertEqual(json.loads(result.stdout)["email"], "builder@example.org")
            self.assertTrue((Path(directory) / "closed").exists())
            self.assertNotIn(b"proxy.invalid", result.stdout + result.stderr)

    def test_login_child_reaches_proxy_and_bypasses_it_for_an_excluded_host(self):
        from contextlib import ExitStack
        from http.server import BaseHTTPRequestHandler, HTTPServer
        from threading import Thread

        seen = []

        class Destination(BaseHTTPRequestHandler):
            def do_GET(self):
                seen.append((self.server.name, self.path))
                self.send_response(200)
                self.end_headers()
                self.wfile.write(self.server.name.encode())

            def log_message(self, *_):
                pass

        with tempfile.TemporaryDirectory() as directory, ExitStack() as cleanup:
            def local(name):
                server = cleanup.enter_context(HTTPServer(("127.0.0.1", 0), Destination))
                server.name = name
                thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
                thread.start()
                cleanup.callback(thread.join)
                cleanup.callback(server.shutdown)
                return server.server_port

            proxy, direct = local("proxy"), local("direct")
            binary = Path(directory) / "fake agy"
            # Both addresses are loopback, even if the client ignores its settings.
            check = f"""
import urllib.request
opener = urllib.request.build_opener(urllib.request.ProxyHandler(urllib.request.getproxies_environment()))
assert opener.open("http://127.0.0.2:{direct}/limit", timeout=2).read() == b"proxy"
assert opener.open("http://127.0.0.1:{direct}/login", timeout=2).read() == b"direct"
"""
            binary.write_text(FAKE.replace("# The CLI takes", check + "\n# The CLI takes")
                              .replace("time.sleep(1.25)", "pass"))
            binary.chmod(0o700)
            result = subprocess.run([sys.executable, "-I", str(PROBE), str(binary)],
                                    env=dict(HOME=directory, PATH=os.defpath, no_proxy="127.0.0.1",
                                             http_proxy=f"http://127.0.0.1:{proxy}"),
                                    capture_output=True, timeout=12)
            self.assertEqual(seen, [("proxy", f"http://127.0.0.2:{direct}/limit"),
                                    ("direct", "/login")])
            self.assertEqual(result.returncode, 0)
            self.assertEqual(json.loads(result.stdout)["email"], "builder@example.org")
            self.assertNotIn(b"127.0.0.", result.stdout + result.stderr)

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

    def test_only_complete_fraction_windows_can_name_a_summary_payer(self):
        def callback(quota, **fields):
            with tempfile.TemporaryDirectory() as directory:
                target = Path(directory) / "login"
                frame = dict(email="test@example.org", plan_tier="Pro", quota=quota, **fields)
                subprocess.run([sys.executable, "-I", "-c", PROBE_API["CALLBACK"], str(target)],
                               input=json.dumps(frame).encode(), check=True, timeout=12)
                return json.loads(target.read_bytes())

        window = dict(remaining_fraction=.75, reset_time="2027-01-05T14:45:00Z")
        complete = {"gemini-5h": window, "gemini-weekly": window}
        expected = dict(email="test@example.org", plan="Pro", quota=complete)
        full = {key: dict(value, unrelated="private") for key, value in complete.items()}
        self.assertEqual(callback(full), expected)
        for conflict in [dict(plan="Workspace"), dict(planTier="Free")]:
            self.assertNotIn("quota", callback(complete, **conflict))
        for bad in [dict(disabled=True), dict(remaining_amount=15), dict(reset_time=None),
                    dict(window="weekly"), dict(id="3p-5h"), dict(remainingFraction=.8),
                    dict(remaining_fraction=1.01), dict(remaining_fraction=True)]:
            with self.subTest(bad=bad):
                self.assertNotIn("quota", callback(dict(complete, **{"gemini-5h": dict(window, **bad)})))
        self.assertNotIn("quota", callback({"gemini-weekly": window}))

    def test_failed_frame_can_neither_activate_a_parked_login_nor_reuse_an_old_one(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "login"

            def send(email, **fields):
                frame = dict(email=email, plan_tier="Pro", quota={"gemini-weekly": {}}, **fields)
                subprocess.run([sys.executable, "-I", "-c", PROBE_API["CALLBACK"], str(target)],
                               input=json.dumps(frame).encode(), check=True, timeout=12)

            for problem in [dict(status="ERROR"), dict(error="failed")]:
                send("active@example.org")
                self.assertEqual(json.loads(target.read_bytes())["email"], "active@example.org")
                send("parked@example.org", **problem)
                self.assertFalse(target.exists())
            send("active@example.org", status="SUCCESS")
            self.assertEqual(json.loads(target.read_bytes())["email"], "active@example.org")

    def test_meter_waits_for_the_complete_frame_after_startup(self):
        second = """
time.sleep(.2)
bucket = dict(remaining_fraction=.4, reset_time="2027-01-05T14:45:00Z")
frame = dict(email="second@example.org", plan_tier="Pro",
             quota={"gemini-5h":bucket, "gemini-weekly":bucket})
subprocess.run(cmd, shell=True, input=json.dumps(frame), text=True, check=True)
"""
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "fake agy"
            binary.write_text(FAKE.replace("time.sleep(30)", second + "time.sleep(30)")
                              .replace("time.sleep(1.25)", "pass"))
            binary.chmod(0o700)
            raw = subprocess.check_output([sys.executable, "-I", str(PROBE), str(binary), "--meter"],
                                          timeout=12)
            login = json.loads(raw)
            self.assertEqual(login["email"], "second@example.org")
            self.assertEqual(login["plan"], "Pro")
            self.assertEqual(sorted(login["quota"]), ["gemini-5h", "gemini-weekly"])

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
