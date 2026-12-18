# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Offline controls for the Tamarin 1.12 result checker."""

import unittest

from report import check_report, check_set


JOIN = """summary of summaries:

analyzed: /tmp/join.spthy

  processing time: 47.21s

  join_possible (exists-trace): analysis incomplete (1 steps)
  join_possible_qr (exists-trace): analysis incomplete (1 steps)
  relay_key_never_added (all-traces): verified (18 steps)
  add_needs_both_confirmations (all-traces): verified (22 steps)
  joined_agrees_with_approver (all-traces): verified (34 steps)
  epoch_key_secret (all-traces): verified (48 steps)

==============================================================================
"""


class ReportTests(unittest.TestCase):
    def test_scoped_join(self):
        check_report("/tmp/join.spthy", JOIN, 0)
        with self.assertRaises(ValueError):
            check_report("/tmp/join-noeq.spthy", JOIN.replace("join.spthy", "join-noeq.spthy"), 0)

    def test_invalid_evidence(self):
        row = "  epoch_key_secret (all-traces): verified (48 steps)"
        for bad in (
            "",
            "summary of summaries:",
            JOIN.replace(row, ""),
            JOIN.replace(row, row + "\n" + row),
            JOIN.replace(row, row + "\n" + row.replace("verified", "falsified - found trace")),
            JOIN.replace(row, row + "\n" + row.replace("epoch_key_secret", "unexpected")),
            JOIN.replace(row, row[:-1]),
            JOIN.replace("exists-trace", "all-traces"),
            JOIN.replace("verified", "analysis incomplete"),
            JOIN.replace("analysis incomplete", "verified"),
            JOIN.replace("join.spthy", "join-noeq.spthy"),
            JOIN.rstrip("=\n"),
            JOIN[:-2],
            JOIN + JOIN,
            "WARNING: the following wellformedness checks failed!\n" + JOIN,
        ):
            with self.subTest(report=bad), self.assertRaises(ValueError):
                check_report("/tmp/join.spthy", bad, 0)
        with self.assertRaises(ValueError):
            check_report("/tmp/join.spthy", JOIN, 42)

    def test_partial_group(self):
        header = JOIN.split("  join_possible")[0].replace("join.spthy", "group.spthy")
        partial = header + "  removal_possible (exists-trace): verified (13 steps)\n" + "=" * 78
        with self.assertRaisesRegex(ValueError, "missing results"):
            check_report("/tmp/group.spthy", partial, 0)

    def test_counterexample_requires_success(self):
        mutant = JOIN.replace("join.spthy", "join-no-mac.spthy").replace(
            "verified", "analysis incomplete"
        ).replace("analysis incomplete (18 steps)", "falsified - found trace (3 steps)")
        check_report("/tmp/join-no-mac.spthy", mutant, 0)
        with self.assertRaises(ValueError):
            check_report("/tmp/join-no-mac.spthy", mutant, 42)
        with self.assertRaises(ValueError):
            check_report("/tmp/join-no-mac.spthy", mutant.replace("found trace", "no trace found"), 0)
        with self.assertRaises(ValueError):
            check_report("/tmp/join-no-mac.spthy", mutant.replace("falsified - found trace", "verified"), 0)

    def test_missing_or_duplicate_variant(self):
        check_set("join", ["join", "join-noeq"])
        for names in ([], ["join"], ["join", "join-noeq", "join"]):
            with self.assertRaises(ValueError):
                check_set("join", names)


if __name__ == "__main__":
    unittest.main()
