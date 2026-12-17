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


def sample():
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
        for j, (owner, description) in enumerate(checks, 3):
            lines += [f"Check {j}: {owner}.assertion.{j}", "\t - Status: SUCCESS",
                      f'\t - Description: "{description}"']
        lines += ["SUMMARY:", " ** 0 of 12 failed", f" ** {i} of {i} cover properties satisfied",
                  "VERIFICATION:- SUCCESSFUL"]
    lines.append("Complete - 4 successfully verified harnesses, 0 failures, 4 total.")
    return "\n".join(lines) + "\n"


class ResultTests(unittest.TestCase):
    def test_complete(self):
        check(sample(), 0)
        check(sample().replace("12 failed", "12 failed (2 unreachable)"), 0)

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
            good.replace(" ** 0 of 12 failed", " ** 0 of 0 failed", 1),
            good.replace("accepted active subcommand", "missing"),
            good.replace("Check 1:", "Other 1:", 1),
            good.replace("12 failed", "12 failed\n ** 1 of 12 failed", 1),
            good.replace("2 of 2 cover", "1 of 2 cover", 1),
            good.replace("Status: SUCCESS", "Status: UNREACHABLE", 1),
            good.replace("r < rows", "True", 1),
            good.replace("screen.screen_epoch >= prev_epoch", "True", 1),
            good + good,
        ]:
            with self.subTest(report=bad[:70]), self.assertRaises(ValueError):
                check(bad, 0)


if __name__ == "__main__":
    unittest.main()
