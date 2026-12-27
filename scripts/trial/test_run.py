# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Prove the trial's exit status without fetching Rex or starting any clients."""
import contextlib
import io
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import run


class TrialExit(unittest.TestCase):
    def trial(self, status, *options):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            script = root / "scripts/trial/run.py"
            script.parent.mkdir(parents=True)
            script.write_text(f"raise SystemExit({status})\n")
            (root / "SPEC.md").write_text("[work.request]")
            (root / "bin").mkdir()
            args = ["run.py", "--bins", str(root / "bin"), "--out", str(root / "out"), *options]
            fixture = SimpleNamespace(new=True, limit=30, says=["work.request"])
            with (patch.object(run, "__file__", str(script)), patch.object(sys, "argv", args),
                  patch.dict(run.JOURNEYS, {"sample.failure": fixture}, clear=True),
                  patch.object(run, "fetch", return_value=script), patch.object(run, "end_all"),
                  patch.object(run, "keep"), patch.object(run.socket, "socket"),
                  contextlib.redirect_stdout(io.StringIO())):
                code = run.main()
            return code, (root / "out/result.txt").read_text()

    def test_empty_failure_message(self):
        with (patch.object(run, "Home"), contextlib.redirect_stdout(io.StringIO()),
              patch.dict(run.JOURNEYS, {"sample.empty": Mock(side_effect=run.Miss())})):
            self.assertEqual(run.alone("sample.empty", None, None, None), 1)

    def test_required(self):
        for status, expected, label in [(1, 1, "FAIL"), (run.SKIPPED, 1, "SKIP"), (0, 0, "PASS")]:
            with self.subTest(status=status):
                code, result = self.trial(status, "--require", "sample.failure")
                self.assertEqual(code, expected)
                self.assertTrue(result.startswith(label), result)
                self.assertNotIn("does not count", result)

    def test_required_trials_cannot_be_left_out(self):
        for args in [[], ["typo"], ["sample.failure", "sample.failure"], ["--list", "sample.failure"],
                     ["--shard", "2/2", "sample.failure"]]:
            with self.subTest(args=args):
                with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                    self.trial(0, "--require", *args)
                self.assertEqual(error.exception.code, 2)

    def test_sweep_reports_new_failure_without_counting_it(self):
        code, result = self.trial(1)
        self.assertEqual(code, 0)
        self.assertTrue(result.startswith("FAIL"), result)


if __name__ == "__main__":
    unittest.main()
