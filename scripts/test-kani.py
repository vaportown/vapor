#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Kani result checks must fail even when an incomplete process exits zero."""

from pathlib import Path
import runpy
import unittest

runner = runpy.run_path(str(Path(__file__).with_name("check-kani.py")))
check = runner["check"]
names = list(runner["EXPECTED"])


def sample(unreachable=False):
    lines = [f"Kani Rust Verifier {runner['VERSION']} (cargo plugin)"]
    for name in names:
        lines.append(f"Checking harness {name}...")
        for i, label in enumerate(runner["EXPECTED"][name], 1):
            lines += [f"Check {i}: {name}.cover.{i}", "\t - Status: SATISFIED",
                      f'\t - Description: "{label}"']
        if name.startswith("screen::"):
            checks = [("screen::kani_proofs::assert_invariants", f"assertion failed: {expr}")
                      for expr in sorted(runner["SCREEN_ASSERTIONS"])]
            checks.append((name, "assertion failed: screen.screen_epoch >= prev_epoch"))
        else:
            checks = [("approval::contains_single_active_subcommand_bytes", "bounds")]
        # Kani reports library checks alongside the protected assertions.
        # Some descriptions wrap, and some checks can be unreachable.
        status = "UNREACHABLE" if unreachable else "SUCCESS"
        lines += [f"Check {i + 1}: memcmp.precondition.1", f"\t - Status: {status}",
                  '\t - Description: "region 1\n    readable"']
        for j, (owner, description) in enumerate(checks, i + 2):
            lines += [f"Check {j}: {owner}.assertion.{j}", "\t - Status: SUCCESS",
                      f'\t - Description: "{description}"']
        suffix = " (1 unreachable)" if unreachable else ""
        lines += ["SUMMARY:", f" ** 0 of {len(checks) + 1} failed{suffix}",
                  f" ** {i} of {i} cover properties satisfied",
                  "VERIFICATION:- SUCCESSFUL"]
    lines.append("Complete - 4 successfully verified harnesses, 0 failures, 4 total.")
    return "\n".join(lines) + "\n"


class ResultTests(unittest.TestCase):
    def test_complete(self):
        check(sample(), 0)
        check(sample(unreachable=True), 0)

    def test_each_check_must_agree_with_the_summary(self):
        good = sample()
        first = good.index("Check 3:")
        last = good.index("Check 4:")
        for label, bad in {
            "lost row": good[:first] + good[last:],
            "duplicate number": good.replace("Check 4:", "Check 3:", 1),
            "duplicate property": good.replace(
                "screen::kani_proofs::assert_invariants.assertion.5",
                "screen::kani_proofs::assert_invariants.assertion.4", 1),
            "missing description": good.replace('\t - Description: "region 1\n    readable"', "", 1),
            "extra status": good.replace("Status: SUCCESS", "Status: SUCCESS\n\t - Status: FAILURE", 1),
            "failed check": good.replace("Status: SUCCESS", "Status: FAILURE", 1),
            "wrong total": good.replace("0 of 2 failed", "0 of 1 failed", 1),
            "missing unreachable count": good.replace("Status: SUCCESS", "Status: UNREACHABLE", 1),
            "extra unreachable count": sample(True).replace("1 unreachable", "2 unreachable", 1),
        }.items():
            with self.subTest(label=label), self.assertRaises(ValueError):
                check(bad, 0)

    def test_process_failure(self):
        with self.assertRaises(ValueError):
            check(sample(), 42)

    def test_harness_and_witness_contract(self):
        good = sample()
        for bad in [
            "", "Kani harnesses pending", good.rsplit("Complete", 1)[0],
            good[good.index("Complete"):],
            good.replace(names[0], names[1]),
            good.replace(names[0], "moved::" + names[0]),
            good.replace("SATISFIED", "UNSATISFIED", 1),
            good.replace("VERIFICATION:- SUCCESSFUL", "", 1),
            good.replace("VERIFICATION:- SUCCESSFUL", "VERIFICATION:- FAILED", 1),
            good.replace(" ** 0 of 2 failed", " ** 0 of 0 failed", 1),
            good.replace("accepted active subcommand", "missing"),
            good.replace("Check 1:", "Other 1:", 1),
            good.replace("2 failed", "2 failed\n ** 1 of 2 failed", 1),
            good.replace("2 of 2 cover", "1 of 2 cover", 1),
            good.replace("contains_single_active_subcommand_bytes.assertion", "other.assertion", 1),
            good.replace("r < rows", "True", 1),
            good.replace("screen.screen_epoch >= prev_epoch", "True", 1),
            good + good,
        ]:
            with self.subTest(report=bad[:70]), self.assertRaises(ValueError):
                check(bad, 0)


if __name__ == "__main__":
    unittest.main()
