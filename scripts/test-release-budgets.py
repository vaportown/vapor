#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise the release size gate with independent pull requests and a shared base."""
from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
tool = runpy.run_path(str(ROOT / "scripts/release-budget.py"))
budgets = tool["sizes"]["budgets"]
MIB = 1024**2
TARGET = "x86_64-unknown-linux-gnu"


def change(pr, runtime=103, installed=133):
    return {
        "pr": pr, "baseRun": 100, "run": 100 + pr,
        "baseCommit": "a" * 40, "commit": f"{pr:040x}",
        "targets": {TARGET: {"runtimeBytes": [95, runtime], "installedBytes": [125, installed]}},
    }


class Budgets(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.entries = self.root / "budgets" / "release"
        config = {"releaseTargets": {TARGET: {"imageMiB": 100 / MIB, "executablesMiB": 130 / MIB}},
                  "trailExecutableMiB": 40 / MIB}
        (self.root / "budgets.json").write_text(json.dumps(config))
        scripts = self.root / "scripts"
        scripts.mkdir()
        shutil.copy(ROOT / "scripts/runtime-sizes.py", scripts)
        self.archive = runpy.run_path(str(scripts / "runtime-sizes.py"))["archive"]
        self.stage = self.root / "stage"
        self.stage.mkdir()
        (self.stage / "vapor").touch()
        (self.stage / "vapord").hardlink_to(self.stage / "vapor")

    def add(self, pr, **kwargs):
        self.entries.mkdir(parents=True, exist_ok=True)
        (self.entries / f"{pr}.json").write_text(json.dumps(change(pr, **kwargs)))

    def check(self, image, installed, trail=40, mode=""):
        for name, size in [("vapor", image), ("vapor-plugin-host", installed - image),
                           ("vapor-trail-1.0.0", trail)]:
            (self.stage / name).write_bytes(b"x" * size)
        output = io.StringIO()
        with patch.dict(os.environ, VAPOR_SIZE_MODE=mode, VAPOR_BUILD_COMMIT="b" * 40), redirect_stdout(output):
            self.archive(TARGET, self.stage)
        if mode:
            return json.loads(output.getvalue().split("VAPOR_SIZE_V1 ")[1])["metrics"]

    def test_independent_changes_keep_one_copy_of_the_spare_bytes(self):
        self.check(100, 130)
        with self.assertRaises(ValueError):
            self.check(101, 130)
        # Each branch starts five bytes under the limit and adds eight.
        # Adding the two overruns would leave only 106 for a 111-byte image.
        self.add(1)
        self.check(108, 138)
        self.add(2, installed=136)
        self.check(111, 144)
        for mode in ("", "standard", "official"):
            metrics = self.check(116, 149, mode=mode)
            if mode:
                self.assertEqual(metrics["imageMiB"]["limit_bytes"], 116)
                self.assertEqual(metrics["executablesMiB"]["limit_bytes"], 149)
                self.assertEqual(metrics["trailExecutableMiB"]["limit_bytes"], 40)
            for sizes in ((117, 149), (116, 150), (116, 149, 41)):
                with self.subTest(mode=mode, sizes=sizes), self.assertRaises(ValueError):
                    self.check(*sizes, mode=mode)

    def test_growth_is_per_metric_and_removing_one_change_preserves_the_other(self):
        self.add(2, runtime=94, installed=136)
        self.add(1)
        self.assertEqual(budgets(self.root, before_pr=1)["releaseTargets"][TARGET],
                         {"imageMiB": 100 / MIB, "executablesMiB": 141 / MIB})
        self.check(108, 149)
        with self.assertRaises(ValueError):
            self.check(109, 149)
        (self.entries / "1.json").unlink()
        self.check(100, 141)
        with self.assertRaises(ValueError):
            self.check(101, 141)

    def test_malformed_or_repeated_changes_fail_closed(self):
        self.add(1)
        other = self.entries / "2.json"
        bad = change(2)
        cases = [
            {**bad, "pr": 3}, {**bad, "run": 101}, {**bad, "commit": change(1)["commit"]},
            {**bad, "commit": "short"}, {**bad, "baseRun": 102}, {**bad, "targets": {}},
            {**bad, "targets": {"other": bad["targets"][TARGET]}}, {**bad, "extra": 1},
            change(2, runtime=94, installed=124), change(2, installed=99),
        ]
        for values in ([95], [95, 9, 9], [False, 10], [-1, 3], [3, 4.5], ["3", 9]):
            invalid = change(2)
            invalid["targets"][TARGET]["runtimeBytes"] = values
            cases.append(invalid)
        for raw in ["{", '{"pr":2,' + json.dumps(bad)[1:], *map(json.dumps, cases)]:
            other.write_text(raw)
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                self.check(90, 120)
        other.unlink()
        other.symlink_to(self.entries / "1.json")
        with self.assertRaises(ValueError):
            self.check(90, 120)

    def test_an_interrupted_write_cannot_publish_a_partial_change(self):
        with patch("os.link", side_effect=InterruptedError), self.assertRaises(InterruptedError):
            tool["save"](self.root, change(1))
        self.assertEqual(list(self.entries.iterdir()), [])
        path = tool["save"](self.root, change(1))
        self.assertEqual(tool["save"](self.root, change(1)), path)
        with self.assertRaises(ValueError):
            tool["save"](self.root, change(1, runtime=111))
        self.assertEqual(json.loads(path.read_text()), change(1))

    def test_a_release_can_fold_one_change_while_another_lands(self):
        base = self.root / "budgets.json"
        original = base.read_bytes()
        first = tool["save"](self.root, change(1))
        folded = budgets(self.root)
        tool["save"](self.root, change(2))
        combined = budgets(self.root)
        self.assertEqual(base.read_bytes(), original)
        base.write_text(json.dumps(folded))
        first.unlink()
        self.assertEqual(budgets(self.root), combined)
        self.check(116, 146)
        with self.assertRaises(ValueError):
            self.check(117, 146)

    def test_merge_check_preserves_timing_edits_but_rejects_a_second_allowance(self):
        def git(*args):
            subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", *args],
                           check=True, cwd=self.root, capture_output=True)

        # Two commits give the check the same first-parent diff as a CI merge.
        with patch.dict(os.environ, PATH=os.environ["PATH"], HOME=str(self.root),
                        GIT_CONFIG_NOSYSTEM="1", clear=True):
            git("init", "-q")
            git("add", "budgets.json")
            git("commit", "-qm", "base")
            self.add(1)
            file = self.root / "budgets.json"
            config = json.loads(file.read_text())
            config["budgets"] = {"sample_ms": {"max": 30}}
            file.write_text(json.dumps(config))
            git("add", "budgets.json", "budgets")
            git("commit", "-qm", "first")
            tool["check_pr"](1, self.root)
            with self.assertRaises(ValueError):
                tool["check_pr"](2, self.root)
            self.add(2)
            config["releaseTargets"][TARGET]["imageMiB"] += 8 / MIB
            file.write_text(json.dumps(config))
            git("add", "budgets.json", "budgets")
            git("commit", "-qm", "second")
            with self.assertRaisesRegex(ValueError, "releaseTargets"):
                tool["check_pr"](2, self.root)
            # A third pull request cannot change or reuse the first PR's evidence.
            self.add(1, runtime=111)
            git("commit", "-qam", "edit someone else's measurement")
            with self.assertRaises(ValueError):
                tool["check_pr"](3, self.root)
            (self.entries / "1.json").unlink()
            git("commit", "-qam", "retire a measurement")
            tool["check_pr"](3, self.root)


class Comparison(unittest.TestCase):
    def setUp(self):
        self.responses = {}
        self.head = "c" * 40
        self.parent = "d" * 40
        self.responses["pulls/1"] = {"head": {"sha": self.head}, "state": "open"}
        self.responses["git/commits/" + self.parent] = {"tree": {"sha": "e" * 40}}
        for run, sha, image, total in [(100, "a" * 40, 95, 125), (101, f"{1:040x}", 103, 133)]:
            job = {"id": run, "run_id": run, "name": f"release / Build ({TARGET})",
                   "status": "completed", "head_sha": self.head}
            self.responses[f"actions/runs/{run}"] = {
                "id": run, "head_sha": self.head, "path": ".github/workflows/ci.yml"}
            self.responses[f"actions/runs/{run}/jobs?per_page=100"] = {"total_count": 1, "jobs": [job]}
            self.responses[f"git/commits/{sha}"] = {
                "sha": sha, "parents": [{"sha": self.parent}, {"sha": self.head}],
                "tree": {"sha": "e" * 40 if run == 100 else "f" * 40},
            }
            record = {"build": "archive", "target": TARGET, "sha": sha, "mode": "standard",
                      "metrics": {"imageMiB": {"bytes": image, "delta_bytes": image - 100},
                                  "executablesMiB": {"bytes": total, "delta_bytes": total - 130}}}
            self.responses[f"actions/jobs/{run}/logs"] = (
                "time VAPOR_SIZE_V1 " + json.dumps(record) + "\n" +
                "time VAPOR_SIZE_V1 " + json.dumps({**record, "mode": "official"}) + "\n")

    def compare(self, base=100, run=101):
        def fetch(path):
            value = self.responses[path]
            return value if isinstance(value, str) else json.dumps(value)
        return tool["compare"](1, base, run, {TARGET: {}}, fetch, checkout=self.head)

    def test_squash_with_the_same_tree_counts_standard_growth_once(self):
        self.assertEqual(self.compare(), change(1))

    def test_find_the_previous_pull_request_or_one_shared_manual_build(self):
        prefix = "actions/workflows/ci.yml/runs?head_sha="
        self.responses[f"{prefix}{self.head}&event=pull_request&per_page=1"] = {"workflow_runs": [{"id": 101}]}
        manual = f"{prefix}{self.parent}&event=workflow_dispatch&per_page=1"
        self.responses[manual] = {"workflow_runs": []}
        self.responses[f"commits/{self.parent}/pulls"] = [
            {"merge_commit_sha": self.parent, "merged_at": "2026-12-29", "head": {"sha": "1" * 40}}]
        self.responses[f"{prefix}{'1' * 40}&event=pull_request&per_page=1"] = {"workflow_runs": [{"id": 100}]}
        self.assertEqual(self.compare(None, None), change(1))
        self.responses[manual] = {"workflow_runs": [{"id": 100}]}
        del self.responses[f"commits/{self.parent}/pulls"]
        self.assertEqual(self.compare(None, None), change(1))

    def test_unrelated_baseline_stale_head_or_partial_log_rejected(self):
        for path, value in [
            ("git/commits/" + self.parent, {"tree": {"sha": "b" * 40}}),
            ("pulls/1", {"head": {"sha": "b" * 40}, "state": "open"}),
            ("actions/jobs/101/logs", ""), ("actions/jobs/101/logs", "time VAPOR_SIZE_V1 {"),
            ("actions/jobs/101/logs", self.responses["actions/jobs/101/logs"] * 2),
            ("actions/runs/101/jobs?per_page=100", {"total_count": 0, "jobs": []}),
        ]:
            with self.subTest(path=path), patch.dict(self.responses, {path: value}), self.assertRaises(ValueError):
                self.compare()


if __name__ == "__main__":
    budgets(ROOT)
    unittest.main()
