# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

import copy
import json
import runpy
import unittest
from pathlib import Path

EVAL = runpy.run_path(str(Path(__file__).with_name("eval-turn-digests.py")))


class TurnDigestEvaluation(unittest.TestCase):
    def setUp(self):
        self.cases = json.loads(EVAL["CASES"].read_text())
        self.outputs = {
            c["id"]: {**copy.deepcopy(c["expected"]), "turn_summary": "Finished the check.",
                      "chapter_title": "Release verification",
                      "finalized_chapter": {"title":"Guide repair", "summary":c["current_chapter"]}
                          if c["turn"] > 1 and c["expected"]["starts_chapter"] else None,
                      "chapter_summary": "The check completed and its result is available."}
            for c in self.cases
        }

    def test_requests_expose_only_the_context_available_at_the_turn(self):
        requests = list(EVAL["requests"](self.cases))
        self.assertEqual(len(requests), 10)
        self.assertEqual({c["expected"]["outcome"] for c in self.cases}, EVAL["OUTCOMES"])
        for request in requests:
            self.assertEqual(set(request["input"]), {"turn", "previous_chapter", "current_chapter", "request", "response"})
            self.assertNotIn("expected", request)
        self.assertTrue(requests[3]["input"]["previous_chapter"])

    def test_only_exact_repetitions_collapse_in_the_reading_estimate(self):
        cases = self.cases[:4]
        responses = {c["id"]: self.outputs[c["id"]] for c in cases}
        for output, chapter in zip(responses.values(), (
            "Checked café.", "Checked cafe\u0301.", "Checked  café.", "Checked café twice."
        )):
            output.update(turn_summary="Checked café.", chapter_summary=chapter)
        score = EVAL["evaluate"](cases, responses)
        self.assertEqual(score["failed_cases"], [])
        self.assertEqual(score["reading"], {"turn_words": 8, "chapter_words": 9,
                                            "identical_pairs": 1, "visible_words": 15})

    def test_two_compulsory_openings_do_not_inflate_boundary_accuracy(self):
        score = EVAL["evaluate"](self.cases, self.outputs)
        self.assertEqual(score["chapter_decisions"], 8)
        self.assertEqual(score["boundaries_correct"], 8)
        self.assertEqual(score["asks_matched"], 2)
        self.outputs["guide.2"]["starts_chapter"] = True
        self.outputs["guide.2"]["finalized_chapter"] = {"title": "Guide repair", "summary":"Verified the guide."}
        self.outputs["guide.3"]["outcome"] = "partial"
        self.outputs["guide.3"]["asks"] = []
        self.outputs["review.2"]["outcome"] = "asked"
        self.outputs["review.2"]["asks"] = ["Vapor has queued the retry."]
        score = EVAL["evaluate"](self.cases, self.outputs)
        self.assertEqual(score["boundaries_correct"], 7)
        self.assertEqual((score["false_asks"], score["missed_asks"]), (1, 1))
        self.assertEqual(score["failed_cases"], ["guide.2", "guide.3", "review.2"])

    def test_incomplete_set_or_invented_question_fails_before_scoring(self):
        with self.assertRaises(ValueError):
            EVAL["evaluate"](self.cases, {})
        self.outputs["review.3"]["asks"] = ["Approve a purchase?"]
        with self.assertRaises(ValueError):
            EVAL["evaluate"](self.cases, self.outputs)

    def test_rejects_a_missing_decision_or_a_completed_turn_with_an_open_ask(self):
        for key, value in (("asks", []), ("outcome", "done")):
            outputs = copy.deepcopy(self.outputs)
            outputs["review.4"][key] = value
            with self.assertRaisesRegex(ValueError, "decision status"):
                case = next(c for c in self.cases if c["id"] == "review.4")
                EVAL["validate"](outputs["review.4"], case)

    def test_invalid_summary_or_first_boundary_is_rejected(self):
        for key, value in (("turn_summary", "long " * 41), ("chapter_summary", "first\nsecond"),
                           ("chapter_title", "long " * 13), ("chapter_title", "Finished the check."),
                           ("finalized_chapter", {"title":"Prior work", "summary":"Checked the draft."}),
                           ("starts_chapter", False), ("starts_chapter", 1)):
            outputs = copy.deepcopy(self.outputs)
            outputs["guide.1"][key] = value
            with self.assertRaises(ValueError):
                EVAL["evaluate"](self.cases, outputs)

    def test_a_boundary_must_finalize_the_previous_chapter(self):
        self.outputs["guide.3"]["finalized_chapter"] = None
        with self.assertRaises(ValueError):
            EVAL["evaluate"](self.cases, self.outputs)


if __name__ == "__main__":
    unittest.main()
