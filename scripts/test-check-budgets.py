#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the release timing gate in a temporary checkout, without a Rust build."""

import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, call, patch


class ReleaseTiming(unittest.TestCase):
    def install_size_fixtures(self, root, sizes):
        # The real gate runs its metric checks and the concurrent suite runner
        # as Python on stdin. Only the seven empty install probes and the fixed
        # size report use the spy. Avoid starting Python to read empty files.
        scripts = root / "scripts"
        (scripts / "stage-runtime.sh").write_text("""
test "$#" = 2 && test "$1" = "$FIXTURE/target/release" &&
test -d "${2%/*}" && mkdir "$2" &&
printf '%s' "$2" > staged && echo stage >> steps
""")
        for script in ["test-runtime-footprint.py", "test-install.py", "test-surface-session.py",
                       "test-install-target.py", "test-install-release-choice.py",
                       "test-install-concurrency.py", "runtime-sizes.py"]:
            (scripts / script).touch()
        # The metric checks and suite runner need only the standard library.
        # Skip repeated site initialization inside the fixture's ten seconds.
        spy = root / "python3"
        spy.write_text("""#!/bin/sh
set -eu
if [ "$1" = - ]; then exec "$PYTHON" -ISB "$@"; fi
script=$1
if [ "$1" = -u ]; then script=$2; fi
test -f "$script" || exit 19
case "$script" in
  "$FIXTURE/scripts/runtime-sizes.py") printf '%s\\n' "$SIZES" ;;
  "$FIXTURE/scripts/test-"*.py) ;;
  *) exit 19 ;;
esac
IFS='|'
printf '%s|%s\\n' "$#" "$*" >> steps
""")
        spy.chmod(0o700)
        return {"PYTHON": sys.executable, "FIXTURE": str(root), "SIZES": sizes}

    def check_size_fixtures(self, root, calls):
        release = Path((root / "staged").read_text())
        # macOS mktemp can choose the user's system temporary directory
        # even with TMPDIR set. The gate must remove its own staging tree.
        self.assertTrue(release.is_absolute())
        self.assertEqual(release.name, "release")
        self.assertFalse(release.parent.exists(), release.parent)
        scripts = root / "scripts"
        install = scripts / "install.sh"

        def command(*args):
            return "|".join(map(str, (len(args), *args)))

        self.assertEqual(calls[:2], [
            command(scripts / "test-runtime-footprint.py", release),
            command(scripts / "test-install.py", install, release / "vapord"),
        ])
        self.assertCountEqual(calls[2:-1], [
            command("-u", scripts / "test-surface-session.py", release),
            command("-u", scripts / "test-install-target.py", install),
            command("-u", scripts / "test-install-release-choice.py", install),
            command("-u", scripts / "test-install.py", install, release / "vapord", release / "vapor"),
            command("-u", scripts / "test-install-concurrency.py", install, release),
        ])
        self.assertEqual(calls[-1], command(scripts / "runtime-sizes.py", root / "target/release", release))

    def run_gate(self, mode, output, expected_rc, sizes=None, *, summary=False, control=True, sample=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / "scripts"
            scripts.mkdir()
            gate = scripts / "check-budgets.sh"
            shutil.copyfile(Path(__file__).with_name(gate.name), gate)
            if control:
                # The gate treats a slow disk as an unavailable diagnostic.
                # Supply a deterministic result here and test measure() below.
                (scripts / "append-wal-control.py").write_text("""
from pathlib import Path
import sys
Path(sys.argv[1], "control.db").touch(exist_ok=False)
with Path("sample.calls").open("a") as calls:
    print("sample", file=calls)
print("fixture p95 123.45 us, p99 678.90 us")
""")
            budgets = {
                "workspace_test_ms": {"max": 3, "unit": "ms", "goal": 1},
                "event_append_us_p95": {"max": 450, "unit": "us", "goal": 200},
                "vt_parse_mb_per_sec": {"min": 10, "unit": "MB/s", "goal": 20},
                "runtime_image_mb": {"max": 20, "unit": "MiB", "goal": 15},
            }
            (root / "budgets.json").write_text(json.dumps({"budgets": budgets}))
            fixture = self.install_size_fixtures(root, sizes) if sizes is not None else {}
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
                     "PACKAGE": "yes" if sizes is not None else "no", **fixture},
                cwd=root, capture_output=True, timeout=10, text=True,
            )
            self.assertEqual(result.returncode, expected_rc, result.stderr)
            self.assertEqual(list(root.rglob("control.db*")), [])
            calls = root / "sample.calls"
            self.assertEqual(calls.read_text() if calls.exists() else "", "sample\n" if sample else "")
            expected = ["compile", "flush", "measure"]
            if expected_rc == 17 or sizes is not None:
                expected.append("build")
            steps = (root / "steps").read_text().splitlines()
            if sizes is not None:
                expected.append("stage")
                self.check_size_fixtures(root, steps[len(expected):])
            self.assertEqual(steps[:len(expected)] if sizes is not None else steps, expected)
            return (root / "summary.md").read_text() if summary else result.stderr

    def test_durable_overrun_reports_context_without_retrying_or_passing(self):
        output = ("PERF_METRIC event_append_us_p95=672.21\n"
                  "PERF_METRIC event_append_us_p99=7195.18\n"
                  "PERF_METRIC event_append_memory_us_p95=31.89\n"
                  "PERF_METRIC vt_parse_mb_per_sec=10")
        summary = self.run_gate("--release-budgets", output, 1, summary=True, sample=True)
        self.assertIn("durable p99 7195.18 us", summary)
        self.assertIn("in-memory p95 31.89 us", summary)
        self.assertIn("WAL control after failure", summary)
        self.assertIn("WAL control after failure · fixture p95 123.45 us, p99 678.90 us", summary)
        self.assertEqual(summary.count("WAL control after failure"), 1)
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

    def test_control_measures_single_commits_after_warmup(self):
        # Exercise the actual SQL and percentile calculation without making
        # the gate's own self-test depend on 288 disk flushes.
        database = Mock()
        database.execute.return_value.fetchone.return_value = ("wal",)
        # Warmups only read the start clock. Descending samples require a sort.
        ticks = [0] * 32 + [t for us in reversed(range(256)) for t in (0, us * 1000)]
        program = Path(__file__).with_name("append-wal-control.py")
        with tempfile.TemporaryDirectory() as directory, \
                patch("sqlite3.connect", return_value=database) as connect, \
                patch("time.perf_counter_ns", side_effect=ticks) as clock:
            measure = runpy.run_path(str(program))["measure"]
            self.assertEqual(measure(Path(directory)), (243.0, 253.0))
            connect.assert_called_once_with(Path(directory, "control.db"), isolation_level=None)
            self.assertEqual(clock.call_count, len(ticks))
        self.assertEqual(database.execute.call_args_list, [
            call("PRAGMA journal_mode=WAL"),
            call("PRAGMA synchronous=FULL"),
            call("CREATE TABLE sample (n INTEGER PRIMARY KEY)"),
        ] + [call("INSERT INTO sample DEFAULT VALUES")] * 288)
        database.close.assert_called_once_with()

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
        for values, failure, sample in [
            ("event_append_us_p95=840.32\nPERF_METRIC vt_parse_mb_per_sec=10", "840.32 us violates", True),
            ("event_append_us_p95=450\nPERF_METRIC vt_parse_mb_per_sec=9", "9.0 MB/s violates", False),
            ("vt_parse_mb_per_sec=10", "missing metric event_append_us_p95", False),
        ]:
            stderr = self.run_gate("--release-budgets", "PERF_METRIC " + values, 1, sample=sample)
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
