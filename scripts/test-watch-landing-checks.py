#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Offline checks for the REST pull request watcher."""
import runpy
import unittest
from pathlib import Path
from unittest.mock import patch

inspect = runpy.run_path(str(Path(__file__).with_name("watch-landing-checks.py")))["inspect"]
SHA = "a" * 40


@patch("builtins.print")
class Watch(unittest.TestCase):
    def setUp(self):
        self.pr = dict(number=42, state="open", mergeable=True, mergeable_state="clean", head={"sha": SHA})
        self.ci = dict(id=5, event="pull_request", head_sha=SHA, status="completed",
                       conclusion="success", path=".github/workflows/ci.yml", name="CI",
                       pull_requests=[{"number": 42}], check_suite_id=7)
        self.required = dict(name="Required", head_sha=SHA, status="completed",
                             conclusion="success", check_suite={"id": 7})
        self.other = dict(self.required, name="Other")
        self.legacy = dict(context="External", state="success")
        self.page = dict(total_count=2, check_runs=[self.required, self.other])

    def run_watch(self, last=None):
        pulls = iter([self.pr, last or self.pr])

        def get(path):
            if path == "pulls/42":
                return next(pulls)
            return {
                "actions/runs/5": self.ci,
                f"commits/{SHA}/check-runs?per_page=100": self.page,
                f"commits/{SHA}/status?per_page=100": dict(sha=SHA, total_count=1, statuses=[self.legacy]),
            }[path]

        return inspect(get, 42, SHA, 5)

    def test_waits_for_every_gate(self, _):
        self.assertIs(self.run_watch(), True)
        self.other.update(status="queued", conclusion=None)
        self.assertIsNone(self.run_watch())
        self.other.update(status="completed", conclusion="failure")
        self.assertIs(self.run_watch(), False)
        self.other.update(conclusion="skipped")
        self.legacy["state"] = "pending"
        self.assertIsNone(self.run_watch())
        self.legacy["state"] = "error"
        self.assertIs(self.run_watch(), False)

    def test_refuses_partial_or_unrelated_evidence(self, _):
        for key, value in (("event", "push"), ("head_sha", "b" * 40), ("pull_requests", []),
                           ("check_suite_id", 8), ("name", "Other")):
            with patch.dict(self.ci, {key: value}), self.assertRaises(ValueError):
                self.run_watch()
        with self.assertRaises(ValueError):
            self.run_watch(dict(self.pr, head=dict(sha="b" * 40)))
        with self.assertRaises(ValueError):
            self.run_watch(dict(self.pr, mergeable=False))
        self.page["total_count"] = 101
        with self.assertRaises(ValueError):
            self.run_watch()


if __name__ == "__main__":
    unittest.main()
