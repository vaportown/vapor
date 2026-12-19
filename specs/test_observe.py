# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

import argparse
from copy import deepcopy
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import observe


RULE = "journal.unknown-no-repeat"
ROTATION = "session.rotation.at-limit"


class Observations(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        pin, cls.entries = observe.catalog()
        cls.source = {"commit": "1" * 40, "tree": "2" * 40, "dirty": False, "spec": pin}

    def setUp(self):
        cases = {key: {**deepcopy(v), "observed": deepcopy(v["expect"])} for key, v in self.entries.items()}
        for case in cases.values():
            if "max_cost" in case:
                case["observed"]["cost"] = case["max_cost"].copy()
        self.report = {"format": 1, "source": self.source.copy(), "host": "aarch64-apple-darwin",
                       "rustc": "rustc 1.97.1", "rules": cases}

    def verify(self):
        observe.check(self.report, self.entries, self.source, saved=True)

    def test_unchanged(self):
        self.verify()

    def test_wrong_answer_despite_identical_receipts(self):
        actual = self.report["rules"][RULE]["observed"]
        self.assertEqual(actual["recovery"]["receipts"], actual["forced_requeue"]["receipts"])
        actual["recovery"]["applications"] = 2
        with self.assertRaisesRegex(ValueError, r"observed\.recovery\.applications 1 -> 2"):
            self.verify()
        actual["recovery"]["applications"] = True
        with self.assertRaisesRegex(ValueError, "applications 1 -> true"):
            self.verify()

    def test_incomplete_observations_and_wrong_observer(self):
        for path in ([RULE], [RULE, "observed", "forced_requeue"], [ROTATION, "observed", "tlc"],
                     [ROTATION, "sources", "specs/validate_trace.py"], [RULE, "meaning", "hash"]):
            with self.subTest(path=path):
                row = self.report["rules"]
                for name in path[:-1]:
                    row = row[name]
                value = row.pop(path[-1])
                with self.assertRaisesRegex(ValueError, "removed"):
                    self.verify()
                row[path[-1]] = value

    def test_a_cheaper_result_needs_the_same_output_and_controls(self):
        row = self.report["rules"]["plugin.region.compose-data"]["observed"]
        row["cost"]["quickjs_calls"] = 0
        with self.assertRaisesRegex(ValueError, "record.*quickjs_calls"):
            self.verify()
        row["builtin"]["icons"] -= 1
        with self.assertRaisesRegex(ValueError, "icons"):
            self.verify()
        row["builtin"]["icons"] += 1
        for cost in (8, -1, False, 7.0, "1"):
            row["cost"]["quickjs_calls"] = cost
            with self.subTest(cost=cost), self.assertRaisesRegex(ValueError, "quickjs_calls"):
                self.verify()
        del row["cost"]
        with self.assertRaisesRegex(ValueError, "expected costs"):
            self.verify()

    def test_other_tree_or_pin_and_dirty_run(self):
        for field in ("commit", "tree", "spec"):
            self.report["source"][field] = "3" * 40
            with self.assertRaisesRegex(ValueError, "source changed"):
                self.verify()
            self.report["source"] = self.source.copy()
        dirty = {**self.source, "dirty": True}
        self.report["source"] = dirty
        observe.check(self.report, self.entries, dirty, saved=False)
        with self.assertRaisesRegex(ValueError, "clean checkout"):
            observe.check(self.report, self.entries, dirty, saved=True)

    def test_filtered_ignored_truncated_duplicate_or_wrong_test(self):
        name = self.entries[RULE]["test"]
        ok = f"test {name} ... ok"
        record = 'observation {"applications":1}'
        header = f"---- {name} stdout ----"
        self.assertEqual(observe.observations([ok, header, record], [name]), {name: {"applications": 1}})
        for lines in (["running 0 tests"], [ok], [ok, record], [ok, header, record, record],
                      [ok, ok, header, record], [ok.replace("ok", "ignored"), header, record],
                      ["test another ... ok", header, record], [ok, "---- another stdout ----", record],
                      [ok, header, record[:-1]], [ok, header, 'observation {"v":2,"v":1}']):
            with self.subTest(lines=lines), self.assertRaises(ValueError):
                observe.observations(lines, [name])

    def test_an_extended_scenario_runs_only_by_exact_name(self):
        rule = "routing.router.single"
        case = self.entries[rule]
        name = case["test"]
        reply = [f"test {name} ... ok", f"---- {name} stdout ----",
                 "observation " + observe.encode(case["expect"])]
        with patch.object(observe.subprocess, "check_output", return_value="rustc test\nhost: test\n"), \
                patch.object(observe, "collect", return_value=reply) as collect:
            result = observe.run({rule: case}, self.source)
        collect.assert_called_once()
        command, = collect.call_args.args
        args = command[command.index("--") + 1:]
        self.assertIn("--exact", args)
        self.assertIn("--include-ignored", args)
        self.assertEqual(args.count(name), 1)
        self.assertEqual(result["rules"][rule]["observed"], case["expect"])

    def test_an_alias_cannot_take_a_lease_while_the_owner_is_held(self):
        rows = self.report["rules"]["routing.router.single"]["observed"]
        row = rows["third-party full, legacy first"]
        row["restart"]["lease"] = "antigravity:local"
        with self.assertRaisesRegex(ValueError, r"restart\.lease"):
            self.verify()
        del row["restart"]
        with self.assertRaisesRegex(ValueError, "restart"):
            self.verify()

    def test_grouped_answers_follow_their_tests_in_any_order(self):
        lines = ["test b ... ok", "test a ... ok", "---- a stdout ----", 'observation {"a":1}',
                 "---- b stdout ----", 'observation {"b":2}']
        self.assertEqual(observe.observations(lines, ["b", "a"]), {"b": {"b": 2}, "a": {"a": 1}})
        with self.assertRaisesRegex(ValueError, "missing"):
            observe.observations(lines[:-1], ["b", "a"])
        with self.assertRaisesRegex(ValueError, "distinct test"):
            observe.observations(lines, ["b", "b"])

    def test_review_keeps_old_rules_and_shows_the_separating_case(self):
        args = argparse.Namespace(job=None, base="HEAD", rules=[])
        after = {RULE: deepcopy(self.entries[RULE])}
        after[RULE]["expect"]["recovery"]["applications"] = 2
        with patch.object(observe, "catalog", return_value=("pin", self.entries)):
            plan = observe.plan(after, args)
        self.assertEqual(plan[ROTATION]["changes"], ["removed"])
        self.assertEqual(plan[RULE]["changes"], ["expect.recovery.applications 1 -> 2"])
        args.job = self.entries[ROTATION]["job"]
        with patch.object(observe, "catalog", return_value=("pin", self.entries)):
            self.assertIn(ROTATION, observe.plan(after, args))

    def test_base_keeps_each_old_case_and_allows_new_examples_and_lower_costs(self):
        before = self.entries
        updated = deepcopy(before)
        updated[RULE]["expect"]["late_ack"] = {"applications": 1}
        updated[RULE]["sources"]["specs/observe.py"] = "f" * 64
        costs = updated["plugin.region.compose-data"]["max_cost"]
        costs["quickjs_calls"] -= 1
        observe.require_progress({}, updated)
        observe.require_progress(before, updated)
        for edit in ("missing", "case", "weaker", "job", "higher", "no_limit", "earlier"):
            candidate = deepcopy(updated)
            if edit == "missing":
                del candidate[RULE]
            elif edit == "case":
                del candidate[RULE]["expect"]["forced_requeue"]
            elif edit == "weaker":
                candidate[RULE]["expect"]["recovery"]["applications"] = True
            elif edit == "job":
                candidate[RULE]["job"] = "formal-tla"
            elif edit == "earlier":
                candidate[RULE]["version"] -= 1
            elif edit == "higher":
                candidate["plugin.region.compose-data"]["max_cost"]["quickjs_calls"] += 2
            else:
                del candidate["plugin.region.compose-data"]["max_cost"]
            with self.subTest(edit=edit), self.assertRaises(ValueError):
                observe.require_progress(before, candidate)

    def test_baseline_without_a_runner_keeps_its_original_expectations(self):
        args = argparse.Namespace(job=None, base="HEAD", rules=[], preserve=True)
        original = deepcopy(self.entries["routing.explain.output"])
        del original["sources"]["specs/observe.py"]
        earlier = {"routing.explain.output": original}
        with patch.object(observe, "catalog", return_value=("pin", earlier)):
            self.assertIn(RULE, observe.plan(self.entries, args))
            weaker = deepcopy(self.entries)
            del weaker["routing.explain.output"]["expect"]["other_reset"]
            with self.assertRaisesRegex(ValueError, "other_reset"):
                observe.plan(weaker, args)

    def test_trusted_reader_requires_the_reviewed_rule_and_observer(self):
        args = argparse.Namespace(job=None, rules=[], commit=self.source["commit"])
        for edit in ("rule", "test", "oracle", "weaker"):
            changed = deepcopy(self.entries)
            if edit == "rule":
                changed.pop(RULE)
            elif edit == "test":
                changed[RULE]["test"] = "something::else"
            elif edit == "oracle":
                changed[ROTATION]["sources"]["specs/validate_trace.py"] = "a" * 64
            else:
                changed[RULE]["expect"]["recovery"]["applications"] = 2
            with self.subTest(edit=edit), patch.object(observe, "catalog", return_value=("pin", changed)):
                with self.assertRaisesRegex(ValueError, "review"):
                    observe.preserved(self.entries, args)
        args.commit = "HEAD"
        with self.assertRaisesRegex(ValueError, "full integration commit"):
            observe.preserved(self.entries, args)
        with self.assertRaisesRegex(ValueError, "expected results from"):
            observe.check(self.report, self.entries, self.source, saved=True, host="x86_64-unknown-linux-gnu")

    def test_no_unknown_or_empty_selection(self):
        args = argparse.Namespace(job=None, rules=["absent"])
        with self.assertRaisesRegex(ValueError, "no observations"):
            observe.selected(self.entries, args)
        args.rules = []
        with self.assertRaisesRegex(ValueError, "empty"):
            observe.selected({}, args)

    def test_catalog_rejects_drift_and_executable_test_selectors(self):
        read = observe.read
        for key, value in (("component", "ios"), ("version", 2), ("job", "any"),
                           ("expect", {}), ("sources", ["specs/../secret"]), ("test", "--ignored")):
            def replace(path, revision):
                data = read(path, revision)
                if path == f"{observe.CASES}/{RULE}.json":
                    return json.dumps({**json.loads(data), key: value})
                return data

            with self.subTest(key=key), patch.object(observe, "read", replace), self.assertRaises(ValueError):
                observe.catalog()


if __name__ == "__main__":
    unittest.main()
