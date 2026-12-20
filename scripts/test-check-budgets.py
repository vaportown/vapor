#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the release timing gate in a temporary checkout, without a Rust build."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


class ReleaseTiming(unittest.TestCase):
    def run_gate(self, mode, output, expected_rc, sizes=None, *, summary=False, control=True):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / "scripts"
            scripts.mkdir()
            gate = scripts / "check-budgets.sh"
            shutil.copyfile(Path(__file__).with_name(gate.name), gate)
            if control:
                shutil.copyfile(Path(__file__).with_name("append-wal-control.py"), scripts / "append-wal-control.py")
            budgets = {
                "workspace_test_ms": {"max": 3, "unit": "ms", "goal": 1},
                "event_append_us_p95": {"max": 450, "unit": "us", "goal": 200},
                "vt_parse_mb_per_sec": {"min": 10, "unit": "MB/s", "goal": 20},
                "runtime_image_mb": {"max": 20, "unit": "MiB", "goal": 15},
            }
            (root / "budgets.json").write_text(json.dumps({"budgets": budgets}))
            if sizes is not None:
                for script in ["stage-runtime.sh", "test-runtime-footprint.py", "test-install.py",
                               "test-surface-session.py", "test-install-target.py",
                               "test-install-release-choice.py", "test-install-concurrency.py"]:
                    (scripts / script).touch()
                (scripts / "runtime-sizes.py").write_text(f"print({sizes!r})\n")
            # Stop before the first expensive step unless the fixture supplies sizes.
            for name, script in {
                "cargo": """
case "$*" in
  *"perf_budgets --no-run") echo compile >> steps ;;
  *"perf_budgets -- --nocapture") echo measure >> steps; echo "$METRICS" ;;
  *"dst_suite"*|build*) echo build >> steps; test "$PACKAGE" = yes || exit 17 ;;
  *) exit 19 ;;
esac
""",
                "sync": "echo flush >> steps",
            }.items():
                executable = root / name
                executable.write_text("#!/bin/sh\n" + script + "\n")
                executable.chmod(0o700)
            result = subprocess.run(
                ["bash", gate, mode],
                env={"PATH": f"{root}:{os.environ['PATH']}", "METRICS": output,
                     "GITHUB_STEP_SUMMARY": str(root / "summary.md"), "TMPDIR": str(root),
                     "PACKAGE": "yes" if sizes is not None else "no"},
                cwd=root, capture_output=True, timeout=10, text=True,
            )
            self.assertEqual(result.returncode, expected_rc, result.stderr)
            self.assertEqual(list(root.rglob("control.db*")), [])
            expected = ["compile", "flush", "measure"]
            if expected_rc == 17 or sizes is not None:
                expected.append("build")
            self.assertEqual((root / "steps").read_text().splitlines(), expected)
            return (root / "summary.md").read_text() if summary else result.stderr

    def test_durable_overrun_reports_context_without_retrying_or_passing(self):
        output = ("PERF_METRIC event_append_us_p95=672.21\n"
                  "PERF_METRIC event_append_us_p99=7195.18\n"
                  "PERF_METRIC event_append_memory_us_p95=31.89\n"
                  "PERF_METRIC vt_parse_mb_per_sec=10")
        summary = self.run_gate("--release-budgets", output, 1, summary=True)
        self.assertIn("durable p99 7195.18 us", summary)
        self.assertIn("in-memory p95 31.89 us", summary)
        self.assertIn("WAL control after failure", summary)
        self.assertIn("256 single-row commits with FULL sync", summary)
        self.assertIn("FAIL", summary)
        self.assertNotIn("runtime_image_mb", summary)

    def test_control_unavailable_keeps_the_original_failure(self):
        metrics = ("PERF_METRIC event_append_us_p95=450.01\n"
                   "PERF_METRIC vt_parse_mb_per_sec=10")
        summary = self.run_gate("--release-budgets", metrics, 1, summary=True, control=False)
        self.assertIn("450.01 us", summary)
        self.assertIn("FAIL", summary)
        self.assertIn("WAL control unavailable", summary)
        self.assertNotIn("durable p99", summary)

    def test_control_refuses_an_existing_database(self):
        with tempfile.TemporaryDirectory() as directory:
            existing = Path(directory, "control.db")
            existing.write_bytes(b"keep")
            program = Path(__file__).with_name("append-wal-control.py")
            result = subprocess.run([sys.executable, "-IB", program, directory],
                                    timeout=7, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("FileExistsError", result.stderr)
            self.assertEqual(existing.read_bytes(), b"keep")

    def test_only_a_slow_durable_append_runs_the_control(self):
        output = ("PERF_METRIC event_append_us_p95=205.11\n"
                  "PERF_METRIC vt_parse_mb_per_sec=30")
        for size, rc in [(None, 1), (20, 0)]:
            with self.subTest(size=size):
                metrics = output if size else output.replace("sec=30", "sec=8")
                sizes = f"PERF_METRIC runtime_image_mb={size}" if size else None
                summary = self.run_gate("--release-budgets", metrics, rc, sizes, summary=True)
                self.assertNotIn("WAL control", summary)
                self.assertNotIn("256.4 us", summary)
                if size:
                    self.assertIn("24.0 MB/s", summary)
                else:
                    self.assertIn("FAIL", summary)

    def test_checks_both_bounds_and_missing_measurements_before_build(self):
        for values, failure in [
            ("event_append_us_p95=840.32\nPERF_METRIC vt_parse_mb_per_sec=10", "840.32 us violates"),
            ("event_append_us_p95=450\nPERF_METRIC vt_parse_mb_per_sec=9", "9.0 MB/s violates"),
            ("vt_parse_mb_per_sec=10", "missing metric event_append_us_p95"),
        ]:
            stderr = self.run_gate("--release-budgets", "PERF_METRIC " + values, 1)
            self.assertIn(failure, stderr)
            self.assertNotIn("runtime_image_mb", stderr)

    def test_final_check_still_requires_release_sizes(self):
        metrics = "PERF_METRIC event_append_us_p95=306.14\nPERF_METRIC vt_parse_mb_per_sec=11"
        for sizes, failure in [
            ("", "missing metric runtime_image_mb"),
            ("PERF_METRIC runtime_image_mb=21", "21.0 MiB violates"),
        ]:
            self.assertIn(failure, self.run_gate("--release-budgets", metrics, 1, sizes))
        self.run_gate("--release-budgets", metrics, 0, "PERF_METRIC runtime_image_mb=20")

    def test_exact_limits_continue_to_qualification(self):
        for mode in ["--release-budgets", "--release"]:
            self.run_gate(mode, "PERF_METRIC event_append_us_p95=450\nPERF_METRIC vt_parse_mb_per_sec=10", 17)


if __name__ == "__main__":
    unittest.main()
