#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Kani result checks must fail even when an incomplete process exits zero."""

from pathlib import Path
import re
import runpy
import unittest

runner = runpy.run_path(str(Path(__file__).with_name("check-kani.py")))
check = runner["check"]
names = list(runner["EXPECTED"])


def sample(unreachable=False, selected=names):
    lines = [f"Kani Rust Verifier {runner['VERSION']} (cargo plugin)"]
    for name in selected:
        lines.append(f"Checking harness {name}...")
        for i, label in enumerate(runner["EXPECTED"][name], 1):
            lines += [f"Check {i}: {name}.cover.{i}", "\t - Status: SATISFIED",
                      f'\t - Description: "{label}"']
        if name.startswith("screen::"):
            checks = [("screen::kani_proofs::assert_invariants", f"assertion failed: {expr}")
                      for expr in sorted(runner["SCREEN_ASSERTIONS"])]
            checks.append((name, "assertion failed: screen.screen_epoch >= prev_epoch"))
        elif name == "question::question_position_is_nonzero_and_bounded":
            checks = [(name, "assertion failed: " + expr) for expr in (
                "(1..=99).contains(&n)", "len == if n < 10 { 1 } else { 2 }",
                "n % 10 == usize::from(bytes[len - 1] - b'0')",
            )]
        elif name == runner["REPORT_HARNESS"]:
            checks = [(name, "assertion failed: " + expr) for expr in (
                "rest.len() < len", "read[0] == 0x1b",
                r"index >= read.len() || !matches!(read[index], b'\r' | b'\n' | 3)",
            )]
        elif name == runner["PREFIX_HARNESS"]:
            checks = [(name, "assertion failed: " + expr) for expr in sorted(runner["PREFIX_ASSERTIONS"])]
        elif name == runner["REFUSAL_HARNESS"]:
            checks = [(name, "assertion failed: " + expr) for expr in sorted(runner["REFUSAL_ASSERTIONS"])]
        elif name == runner["CHECK_HARNESS"]:
            checks = [(name, "assertion failed: " + expr) for expr in sorted(runner["CHECK_ASSERTIONS"])]
        elif name == runner["DOCK_HARNESS"]:
            checks = [(name, "assertion failed: " + expr) for expr in sorted(runner["DOCK_ASSERTIONS"])]
        elif name in runner["APPROVAL_ASSERTIONS"]:
            checks = [(name, "assertion failed: " + expr)
                      for expr in runner["APPROVAL_ASSERTIONS"][name]]
            if name == "approval::kani_proofs::proof_active_subcommand_rejects_comments_quotes_and_missing_bytes":
                checks.append(("approval::contains_single_active_subcommand_bytes", "bounds"))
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
    lines.append(f"Complete - {len(selected)} successfully verified harnesses, 0 failures, {len(selected)} total.")
    return "\n".join(lines) + "\n"


class ResultTests(unittest.TestCase):
    def test_declared_proofs_match_the_reviewed_list(self):
        # Catch a new proof at preflight. The verifier must still report each
        # fully qualified name, its successful checks and its witnesses.
        root = Path(__file__).resolve().parents[1]
        declared = []
        for crate in runner["CRATES"]:
            src = root / "crates" / crate / "src"
            for path in src.rglob("*.rs"):
                text = path.read_text()
                proofs = re.findall(r"#\[kani::proof\]\s*(?:#\[.*\]\s*)*fn (\w+)\(", text)
                self.assertEqual(len(proofs), text.count("#[kani::proof]"), path)
                declared.extend(proofs)
        self.assertCountEqual(declared, [name.split("::")[-1] for name in names])

    def test_prefix_and_typed_input_harnesses_and_crates(self):
        good = sample()
        crate_for = runner["crate_for"]
        for name, expected_crate, required_texts in (
            (
                runner["PREFIX_HARNESS"],
                "vapor-vt",
                (
                    "consumed > 0 && consumed <= split",
                    "full_kind == kind",
                    "split == 0 || prefix[0] == 0x1b",
                    "report boundary stable under trailing bytes",
                    "buffered prefix completes as six-byte pointer",
                ),
            ),
            (
                runner["REFUSAL_HARNESS"],
                "vapor-core",
                (
                    "is_control == (res == Some(TypedTextRefused::Control))",
                    "is_layout == (res == Some(TypedTextRefused::Layout))",
                    "esc refused",
                    "bidi override refused",
                ),
            ),
            (
                runner["CHECK_HARNESS"],
                "vapor-core",
                (
                    r"b != 0x1b && b != b'\r' && b != b'\n' && b != 0x7f",
                    "!(0x2028..=0x202E).contains(&cp)",
                    "csi escape refused",
                    "osc escape refused",
                    "hidden tag refused",
                ),
            ),
        ):
            self.assertIn(name, names)
            self.assertEqual(crate_for(name), expected_crate)
            for text in required_texts:
                with self.subTest(harness=name, text=text):
                    self.assertIn(text, good)
                    with self.assertRaises(ValueError):
                        check(good.replace(text, "unrelated", 1), 0)

    def test_the_last_rows_need_their_assertions_and_witnesses(self):
        name = runner["DOCK_HARNESS"]
        good = sample(selected=[name])
        check(good, 0, [name])
        for text in (*runner["DOCK_ASSERTIONS"], *runner["EXPECTED"][name]):
            with self.subTest(text=text):
                self.assertIn(text, good)
                with self.assertRaises(ValueError):
                    check(good.replace(text, "unrelated", 1), 0, [name])

    def test_numbered_question_bounds_are_required(self):
        name = "question::question_position_is_nonzero_and_bounded"
        good = sample(selected=[name])
        check(good, 0, [name])
        for expr in ("(1..=99)", "len == if n < 10", "n % 10 =="):
            with self.assertRaisesRegex(ValueError, "missing successful checks"):
                check(good.replace(expr, "absent"), 0, [name])

    def test_terminal_report_assertions_and_witnesses(self):
        good = sample()
        name = "terminal_input::short_reports_cannot_hide_submit_or_cancel"
        self.assertIn(name, names)
        witness = f"{name}.cover.2\n\t - Status: "
        with self.assertRaisesRegex(ValueError, "UNSATISFIABLE"):
            check(good.replace(witness + "SATISFIED", witness + "UNSATISFIABLE"), 0)
        for text in (
            "rest.len() < len", "read[0] == 0x1b", "index >= read.len()", "read[index]",
            r"b'\r' | b'\n' | 3",
            "complete six-byte terminal report", "return after a report",
            "line feed after a report", "cancel after a report",
            name + ".assertion.", name + ".cover.",
        ):
            with self.subTest(text=text):
                self.assertIn(text, good)
                with self.assertRaises(ValueError):
                    check(good.replace(text, "unrelated", 1), 0)

    def test_approval_assertions_and_witnesses(self):
        good = sample()
        for name, exprs in runner["APPROVAL_ASSERTIONS"].items():
            self.assertIn(name, names)
            for expr in exprs:
                with self.subTest(name=name, expr=expr):
                    self.assertIn(expr, good)
                    with self.assertRaises(ValueError):
                        check(good.replace(expr, "unrelated", 1), 0)
            for witness in runner["EXPECTED"][name]:
                with self.subTest(name=name, witness=witness):
                    self.assertIn(witness, good)
                    with self.assertRaises(ValueError):
                        check(good.replace(witness, "unrelated", 1), 0)

    def test_parallel_results_belong_to_the_selected_proof(self):
        for index, name in enumerate(names):
            good = sample(selected=[name])
            check(good, 0, [name])
            with self.assertRaises(ValueError):
                check(good, 0, [names[index - 1]])
            with self.assertRaises(ValueError):
                check(good.rsplit("Complete", 1)[0], 0, [name])
            with self.assertRaises(ValueError):
                check(good, -15, [name])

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
