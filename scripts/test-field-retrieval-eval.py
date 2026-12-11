# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

import json
from pathlib import Path
import runpy
import subprocess
import sys
import unittest


EVAL = Path(__file__).with_name("eval-field-retrieval.py")


def fixture():
    return {
        "version": 1, "seed": "a" * 32, "sample_size": 4,
        "receipts": [
            {"id": f"{i:032x}", "result_count": i, "latency_ms": 10 * i,
             "cited": (None, False, True, True)[i],
             "task_outcome": (None, "accepted", "corrected", "accepted")[i]}
            for i in range(4)
        ],
        "feedback": [],
    }


def call(action, data, digest=None):
    args = [sys.executable, str(EVAL), action]
    if action == "score":
        if digest is None:
            clean = call("sample", {**data, "feedback": []})
            digest = json.loads(clean.stdout)["cohort_digest"] if clean.returncode == 0 else "0" * 64
        args.extend(["--cohort", digest])
    return subprocess.run(args, input=json.dumps(data),
                          capture_output=True, text=True, timeout=5)


class Grades(unittest.TestCase):
    def test_portable_grade_schema_matches_the_envelope_vocabulary(self):
        schema = json.loads((EVAL.parents[1] / "docs/field-retrieval-feedback.schema.json").read_bytes())
        evaluator = runpy.run_path(str(EVAL))
        self.assertFalse(schema["additionalProperties"])
        self.assertEqual(set(schema["required"]), {"id", "usefulness", "rank", "evidence"})
        for field in ("usefulness", "evidence"):
            self.assertEqual(schema["properties"][field]["enum"], list(evaluator[field.upper()]))

    def test_sample_is_stable_without_replacement(self):
        data = fixture()
        data["sample_size"] = 2
        frozen = json.loads(call("sample", data).stdout)
        first = frozen["sampled_ids"]
        self.assertEqual(first, [f"{i:032x}" for i in (3, 1)])
        self.assertEqual(frozen["cohort_digest"], "c2fe02d7ff875d66e396b211cbd3b64444eef18af701be639cac99a54f1fa65c")
        data["receipts"].reverse()
        self.assertEqual(first, json.loads(call("sample", data).stdout)["sampled_ids"])
        self.assertEqual(len(set(first)), 2)

    def test_separates_unknowns_and_outcomes(self):
        data = fixture()
        ids = [r["id"] for r in data["receipts"]]
        data["feedback"] = [
            {"id": ids[2], "usefulness": "helpful", "rank": 2, "evidence": "partial"},
            {"id": ids[0], "usefulness": "unsure", "rank": None, "evidence": "unchecked"},
            {"id": ids[3], "usefulness": "misleading", "rank": 1, "evidence": "unsupported"},
        ]
        result = json.loads(call("score", data).stdout)
        self.assertEqual((result["eligible"], result["answered"], result["unanswered"]), (4, 3, 1))
        self.assertEqual(result["helpful_count_bounds_in_sample"], [1, 3])
        self.assertEqual(result["usefulness"]["misleading"], 1)
        self.assertEqual(result["unranked_answers"], 1)
        self.assertEqual(result["evidence_at_named_rank"]["2"]["partial"], 1)
        self.assertEqual(result["evidence_at_named_rank"]["1"]["unsupported"], 1)
        self.assertEqual(result["returned_passages"], 6)
        self.assertEqual(result["citation_unknown"], 1)
        self.assertEqual(result["task_outcomes_per_retrieval"]["accepted"], 2)
        self.assertEqual(result["latency_ms"], {"p50": 10, "p95": 30})
        self.assertNotIn(ids[2], json.dumps(result))

    def test_empty_cohort_leaves_latency_unknown(self):
        data = fixture()
        data.update(receipts=[], sample_size=0)
        result = json.loads(call("score", data).stdout)
        self.assertEqual(result["helpful_count_bounds_in_sample"], [0, 0])
        self.assertIsNone(result["latency_ms"]["p95"])

    def test_scoring_rejects_cohort_drift(self):
        data = fixture()
        digest = json.loads(call("sample", data).stdout)["cohort_digest"]
        data["receipts"][1]["latency_ms"] += 1
        self.assertEqual(call("score", data, digest).returncode, 2)

    def test_rejects_unknown_duplicate_and_uninvited_grades(self):
        for invalid in ("unknown", "duplicate", "uninvited", "rank", "unchecked-rank", "bool-rank"):
            with self.subTest(invalid=invalid):
                data = fixture()
                grade = {"id": data["receipts"][1]["id"], "rank": 1,
                         "usefulness": "helpful", "evidence": "supported"}
                data["feedback"] = [grade]
                if invalid == "unknown":
                    grade["id"] = "e" * 32
                elif invalid == "duplicate":
                    data["feedback"].append(grade.copy())
                elif invalid == "uninvited":
                    data["sample_size"] = 0
                elif invalid == "rank":
                    grade["rank"] = 2
                elif invalid == "unchecked-rank":
                    grade["rank"] = None
                else:
                    grade["rank"] = True
                self.assertEqual(call("score", data).returncode, 2)

    def test_rejects_private_fields_without_echoing_them(self):
        data = fixture()
        data["receipts"][0]["query"] = "private text sentinel"
        result = call("score", data)
        self.assertEqual(result.returncode, 2)
        self.assertNotIn("private text sentinel", result.stderr + result.stdout)

    def test_unchecked_evidence_cannot_claim_an_inspected_rank(self):
        data = fixture()
        data["feedback"] = [{"id": data["receipts"][2]["id"], "usefulness": "helpful",
                             "rank": 1, "evidence": "unchecked"}]
        self.assertEqual(call("score", data).returncode, 2)

    def test_declines_are_optional_disjoint_and_counted_separately(self):
        data = fixture()
        data["sample_size"] = 3
        frozen = json.loads(call("sample", data).stdout)
        first, second, third = frozen["sampled_ids"]
        digest = frozen["cohort_digest"]
        data["declined_ids"] = [second]
        data["feedback"] = [{"id": first, "usefulness": "unsure", "rank": None,
                             "evidence": "unchecked"}]
        result = json.loads(call("score", data, digest).stdout)
        self.assertEqual((result["unsampled"], result["answered"], result["declined"],
                          result["no_recorded_response"]), (1, 1, 1, 1))
        self.assertEqual(result["helpful_count_bounds_in_sample"], [0, 3])
        self.assertNotIn(first, json.dumps(result))
        unsampled = next(r["id"] for r in data["receipts"] if r["id"] not in (first, second, third))
        for invalid in ([first], [second, second], [unsampled], "private text sentinel"):
            with self.subTest(invalid=invalid):
                self.assertEqual(call("score", {**data, "declined_ids": invalid}, digest).returncode, 2)
        self.assertEqual(call("sample", {**data, "feedback": []}).returncode, 2)

    def test_malformed_duplicate_and_oversized_inputs_fail_without_echo(self):
        for payload in (b'{"seed":"private text sentinel","seed":0}', b"\xff",
                        b"[" * 1500 + b"]" * 1500, b" " * (8 * 1024 * 1024 + 1)):
            result = subprocess.run([sys.executable, str(EVAL), "sample"], input=payload,
                                    capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 2)
            self.assertEqual(result.stdout, b"")
            self.assertNotIn(b"private text sentinel", result.stderr)
            self.assertNotIn(b"Traceback", result.stderr)

    def test_dense_pass_sampling_replays_and_keeps_empty_lookups(self):
        data = fixture()
        data.update(version=2, sample_size=2)
        for i, row in enumerate(data["receipts"]):
            row["pass_id"] = "a" * 32 if i == 0 else "b" * 32
        original = json.loads(call("sample", data).stdout)
        ids = original["sampled_ids"]
        self.assertEqual(original["eligible_passes"], 2)
        self.assertEqual(original["cohort_digest"], "525e17b51c32e26745b9ab1d32de21222c44565a692a7493101b22b136976be9")
        self.assertEqual(ids, [f"{i:032x}" for i in (1, 0)])
        self.assertEqual(original["pass_sampling_fraction"], [2, 2])
        self.assertEqual(original["lookup_sampling_fractions"], {ids[0]: [2, 6], ids[1]: [2, 2]})
        self.assertEqual(len(ids), 2)
        self.assertIn(data["receipts"][0]["id"], ids)
        data["receipts"].reverse()
        self.assertEqual(original, json.loads(call("sample", data).stdout))
        data["feedback"] = [
            {"id": ids[0], "rank": None, "usefulness": "missing", "evidence": "unchecked"},
            {"id": ids[1], "rank": None, "usefulness": "unsure", "evidence": "unchecked"},
        ]
        result = json.loads(call("score", data, original["cohort_digest"]).stdout)
        self.assertEqual((result["eligible"], result["eligible_passes"], result["usable_pass_grades"]), (4, 2, 1))
        data["receipts"][0]["pass_id"] = "c" * 32
        self.assertEqual(call("score", data, original["cohort_digest"]).returncode, 2)

    def test_distinct_pass_limit_and_missing_id(self):
        data = fixture()
        data["version"] = 2
        self.assertEqual(call("sample", data).returncode, 2)
        for row in data["receipts"]:
            row["pass_id"] = "1" * 32
        self.assertEqual(call("sample", data).returncode, 2)

    def test_planning_uses_usable_answers_and_flags_shortfall(self):
        def plan(passes, invited, usable):
            return subprocess.run([sys.executable, str(EVAL), "plan", "--passes", str(passes),
                                   "--previous-invited", str(invited), "--previous-usable", str(usable)],
                                  capture_output=True, text=True, timeout=5)
        for passes, count, reachable in [(40, 40, False), (100, 72, True), (250, 72, True)]:
            result = json.loads(plan(passes, 20, 14).stdout)
            self.assertEqual(result["planned_invitations"], count)
            self.assertEqual(result["target_reachable_at_observed_yield"], reachable)
        self.assertIsNone(json.loads(plan(40, 0, 0).stdout)["expected_usable_grades"])
        self.assertIs(json.loads(plan(40, 0, 0).stdout)["target_reachable_at_observed_yield"], False)
        self.assertEqual(json.loads(plan(0, 10, 0).stdout)["planned_invitations"], 0)
        self.assertEqual(plan(200, 3, 4).returncode, 2)


if __name__ == "__main__":
    unittest.main()
