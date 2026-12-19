#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Protect release fixture coverage, shared deadlines, and failure propagation."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import re
import runpy
import subprocess
import unittest
from unittest.mock import patch

runner = runpy.run_path(str(Path(__file__).with_name("runtime-suites.py")))


class RuntimeSuites(unittest.TestCase):
    def test_nested_archive_fixtures_match_the_release_filter(self):
        # Follow references from the largest archive plan. The standalone
        # limits preview runs only with --case limits, outside this plan.
        scripts = Path(__file__).resolve().parent
        entries = runner["plan"](Path("/fixture"), "x86_64-unknown-linux-gnu")
        pending = [Path(cmd[1]).name for cmd, _ in entries] + ["test-release-archive.py"]
        seen = set()
        while pending:
            name = pending.pop()
            if name in seen or name == "test-mission-limits.py":
                continue
            seen.add(name)
            pending.extend(re.findall(r"\b(test-[\w-]+\.py)\b", (scripts / name).read_text()))
        workflow = (scripts.parent / ".github/workflows/ci.yml").read_text()
        release = [line.strip() for line in workflow.splitlines() if line.strip().startswith("RELEASE=")]
        inputs = "".join(f"scripts/{name}\n" for name in sorted(seen))
        unmatched = subprocess.run(["bash", "-eu", "-c", "\n".join([*release, 'grep -Ev "$RELEASE"'])],
                                   input=inputs, text=True, capture_output=True, timeout=10)
        self.assertEqual(unmatched.returncode, 1, unmatched.stdout + unmatched.stderr)

    def test_plan(self):
        consumer = ["daemon-restart-guard", "install", "prompt-history-package",
                    "session-approval", "chapter-reader", "trail"]
        for target, expected in [
            (None, ["mission-shadow-plan", "local-file-commands"]),
            ("x86_64-unknown-linux-gnu", [*consumer, "host-health-record"]),
            ("aarch64-apple-darwin", consumer),
            ("x86_64-unknown-linux-musl", consumer),
            ("aarch64-unknown-linux-musl", consumer),
        ]:
            suites = runner["plan"](Path("/fixture"), target)
            missions = [entry for entry in suites if "--case" in entry[0]]
            self.assertCountEqual([cmd[-1] for cmd, _ in missions],
                                  ["lifecycle", "digest", "automatic", "spare", "keep", "edit", "fuel"])
            for cmd, limit in missions:
                self.assertEqual(Path(cmd[1]), runner["MISSION"])
                self.assertEqual(cmd[2:4], ["/fixture", "--case"])
                self.assertEqual(limit, 180 if target else 240)
            self.assertCountEqual([Path(cmd[1]).stem for cmd, _ in suites if "--case" not in cmd],
                                  ["test-" + name for name in expected])

    def test_expired_mission_budget_cannot_start_another_process(self):
        entry = runner["plan"](Path("/fixture"), None)[0]
        with patch("time.monotonic", return_value=241), patch("subprocess.run") as spawn:
            result, _ = runner["run"](entry, 1)
        spawn.assert_not_called()
        self.assertTrue(result["timed_out"])
        self.assertEqual(result["exit"], 124)

    def test_report_every_result_and_fail_for_exit_or_timeout(self):
        for failure, code in [(subprocess.CompletedProcess([], 7, "broken"), 7),
                              (subprocess.TimeoutExpired([], 1, output=b"broken"), 124)]:
            out, err = io.StringIO(), io.StringIO()
            results = [failure, subprocess.CompletedProcess([], 0, "ok")]
            with patch("subprocess.run", side_effect=results), redirect_stdout(out), redirect_stderr(err):
                with self.assertRaises(subprocess.CalledProcessError) as raised:
                    runner["exercise"]([(["python3", "bad.py"], 1), (["python3", "good.py"], 1)], 1)
            self.assertEqual(raised.exception.returncode, code)
            self.assertIn("bad.py", err.getvalue())
            self.assertIn("broken", out.getvalue())
            summaries = [json.loads(line.removeprefix("runtime-suite ")) for line in out.getvalue().splitlines()
                         if line.startswith("runtime-suite ")]
            self.assertCountEqual([(row["suite"], row["exit"], row["timed_out"]) for row in summaries],
                                  [("bad", code, code == 124), ("good", 0, False)])


if __name__ == "__main__":
    unittest.main()
