# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Prove the trial's exit status and its terminal without fetching Rex or starting any clients."""
import contextlib
import io
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import run
from journeys import answers
from terminal import Screen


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


class TrialTerminal(unittest.TestCase):
    def test_resized_question_waits_for_its_own_frame(self):
        def pane(cols):
            left, right = "━━ ? Question ", " F6 fold · ←→ · ↵ send · Esc back ━━"
            rule = left + "━" * (cols - len(left + right)) + right
            return "client\n" + rule + "\n▸ Settings   Preferences   Options\n" + answers.ASKED
        home = SimpleNamespace(app=Mock(), screens=[], say=Mock(), picture=Mock())
        home.app.text.side_effect = [pane(99), pane(80).replace("Preferences", ""), pane(80)]
        with patch("home.time.sleep"):
            run.Home.front(home, answers.ASKED, *answers.OPTIONS, ready=lambda frame: answers.expanded_at(frame, 80), picture="resized")
        home.picture.assert_called_once_with("resized", pane(80))
        self.assertFalse(answers.expanded_at(pane(80) + "\n" + pane(99), 80))
        self.assertFalse(answers.expanded_at(pane(80).replace("Esc back ━━", "Esc back"), 80))

    def test_wrong_width_does_not_count_even_if_every_word_matches(self):
        home = SimpleNamespace(app=Mock(), screens=[], say=Mock(), picture=Mock())
        home.app.text.return_value = "━━ ? Question " + "━" * 49 + " F6 fold · ←→ · ↵ send · Esc back ━━"
        with patch("home.time.monotonic", side_effect=[0, 21]), self.assertRaises(run.Miss):
            run.Home.front(home, "F6 fold", "↵ send", ready=lambda frame: answers.expanded_at(frame, 80), picture="resized")
        home.picture.assert_not_called()


    def test_only_the_rows_of_a_region_scroll(self):
        screen = Screen(cols=6, rows=5)
        screen.feed("\x1b[5;1Hbelow\x1b7\x1b[1;4r")
        self.assertEqual((screen.x, screen.y), (0, 0))
        screen.feed("\r\n".join(str(n) for n in range(1, 8)) + "\x1b[9B")
        self.assertEqual(screen.text(), "4\n5\n6\n7\nbelow\n")
        self.assertEqual(screen.y, 3)
        screen.feed("\x1bD\x1b[r\x1b8!")
        self.assertEqual(screen.text(), "5\n6\n7\n\nbelow!\n")


if __name__ == "__main__":
    unittest.main()
