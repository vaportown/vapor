#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Run all vapor-vt harnesses and check the pinned verifier's regular output."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import os
import re
import subprocess
import sys
import tempfile

VERSION = "0.68.0"
REPORT_HARNESS = "terminal_input::short_reports_cannot_hide_submit_or_cancel"
# Keep these expectations independent of source discovery. Moving a harness to
# another file cannot turn off verification. Renaming one requires review.
EXPECTED = {
    "approval::kani_proofs::proof_contains_single_active_subcommand_bytes_no_panic": (
        "accepted active subcommand", "rejected nonempty subcommand",
    ),
    "question::question_position_is_nonzero_and_bounded": ("accepted the last two-digit number",),
    "screen::kani_proofs::proof_arbitrary_byte_feed_invariants": (
        "byte input advances epoch",
    ),
    "screen::kani_proofs::proof_escaped_byte_invariants": (
        "escape moves the rows down",
    ),
    "screen::kani_proofs::proof_character_of_several_bytes_invariants": (
        "the last byte makes a character",
    ),
    "screen::kani_proofs::proof_character_of_any_width_invariants": (
        "a wide character begins in the next row", "a mark joins the character before it",
    ),
    "screen::kani_proofs::proof_csi_cursor_moves_and_erases_invariants": (
        "cursor reaches corner", "full display erase command",
    ),
    "screen::kani_proofs::proof_ink_of_a_letter_invariants": (
        "a letter joins the part over a blank",
    ),
    "screen::kani_proofs::proof_scrollback_cap_under_repeated_line_feeds": (
        "scrollback cap reached",
    ),
    REPORT_HARNESS: (
        "complete six-byte terminal report", "return after a report",
        "line feed after a report", "cancel after a report",
    ),
}


SCREEN_ASSERTIONS = {
    "screen.rows() == rows", "screen.cols() == cols", "screen.grid().len() == rows",
    "row.len() == cols", "screen.scrollback_len() <= max_scrollback", "r < rows", "c < cols",
    "row[0] != WIDE_END", "state.marks.iter().all(|(col, _)| *col < cols)",
}


def check_totals(name, body):
    # The verifier numbers assertions and covers together, but reports their
    # totals separately. Rebuild the summary from the individual results.
    rows = re.findall(
        r'^Check (\d+): (.+)\n[ \t]*- Status: (\w+)\n[ \t]*- Description: "', body, re.M,
    )
    if (len(rows) != len(re.findall(r"^Check ", body, re.M))
            or len(rows) != len(re.findall(r"^[ \t]*- Status:", body, re.M))):
        raise ValueError(f"{name} has incomplete check results")
    if len({prop for _, prop, _ in rows}) != len(rows):
        raise ValueError(f"{name} has duplicate check results")
    counts = Counter()
    for index, (number, prop, status) in enumerate(rows, 1):
        allowed = ("SATISFIED",) if ".cover." in prop else ("SUCCESS", "UNREACHABLE")
        if number != str(index):
            raise ValueError(f"{name} expected check {index}, got {number}: {prop} {status}")
        if status not in allowed:
            raise ValueError(f"{name} check {index} ({prop}) reported {status}, expected {' or '.join(allowed)}")
        counts[status] += 1
    unreachable = counts["UNREACHABLE"]
    total = counts["SUCCESS"] + unreachable
    expected = f"0 of {total} failed" + (f" ({unreachable} unreachable)" if unreachable else "")
    if not total or re.findall(r"^ \*\* (.* failed.*)$", body, re.M) != [expected]:
        raise ValueError(f"{name} expected one summary with {expected}")


def check(report, status, selected=tuple(EXPECTED)):
    if status != 0:
        raise ValueError(f"cargo kani exited {status}")
    report = re.sub(r"\x1b\[[0-9;]*m", "", report)
    if re.findall(r"^Kani Rust Verifier (.+)$", report, re.M) != [f"{VERSION} (cargo plugin)"]:
        raise ValueError(f"expected Kani {VERSION}")
    count = len(selected)
    summary = f"Complete - {count} successfully verified harnesses, 0 failures, {count} total."
    if not report.rstrip().endswith(summary) or report.count("Complete - ") != 1:
        raise ValueError("missing or conflicting Kani summary")

    blocks = re.split(r"^Checking harness (.+?)\.\.\.$", report, flags=re.M)
    names = blocks[1::2]
    if Counter(names) != Counter(selected):
        raise ValueError(f"expected each protected harness exactly once, got {names}")
    for name, body in zip(names, blocks[2::2]):
        if re.findall(r"^VERIFICATION:- (.+)$", body, re.M) != ["SUCCESSFUL"]:
            raise ValueError(f"{name} has no unique success")
        check_totals(name, body)
        assertions = re.findall(
            r'^Check \d+: (\S+)\.assertion\.\d+\n\s*- Status: SUCCESS\n'
            r'\s*- Description: "(.*)"$', body, re.M,
        )
        required = set()
        if name.startswith("screen::"):
            required = {("screen::kani_proofs::assert_invariants", f"assertion failed: {expr}")
                        for expr in SCREEN_ASSERTIONS}
            required.add((name, "assertion failed: screen.screen_epoch >= prev_epoch"))
        elif name == "question::question_position_is_nonzero_and_bounded":
            required = {(name, f"assertion failed: {expr}") for expr in (
                "(1..=99).contains(&n)", "len == if n < 10 { 1 } else { 2 }",
                "n % 10 == usize::from(bytes[len - 1] - b'0')",
            )}
        elif name == REPORT_HARNESS:
            required = {(name, f"assertion failed: {expr}") for expr in (
                "rest.len() < len", "read[0] == 0x1b",
                r"index >= read.len() || !matches!(read[index], b'\r' | b'\n' | 3)",
            )}
        elif not any(owner == "approval::contains_single_active_subcommand_bytes"
                     for owner, _ in assertions):
            raise ValueError(f"{name} has no successful subcommand checks")
        if not required.issubset(assertions):
            raise ValueError(f"{name} missing successful checks: {required.difference(assertions)}")
        # A successful proof alone allows unreachable cover properties.
        covers = re.findall(
            r"^Check \d+: (\S+)\.cover\.\d+\n\s*- Status: (\w+)\n\s*- Description: \"(.*)\"$",
            body, re.M,
        )
        expected = [(name, "SATISFIED", message) for message in EXPECTED[name]]
        n = len(expected)
        if re.findall(r"^ \*\* (.* cover properties satisfied)$", body, re.M) != [
            f"{n} of {n} cover properties satisfied"
        ]:
            raise ValueError(f"{name} missing witness summary")
        if Counter(covers) != Counter(expected) or body.count(".cover.") != len(expected):
            raise ValueError(f"{name}: incomplete or unreachable witnesses: {covers}")


def verify(name):
    # Kani writes intermediate files alongside the crate. Give each proof its own build.
    with tempfile.TemporaryDirectory(prefix="vapor-kani-") as target:
        return subprocess.run(
            ["cargo", "kani", "-p", "vapor-vt", "--output-format", "regular", "--harness", name, "--exact"],
            env={**os.environ, "CARGO_TARGET_DIR": target},
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=1100,
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", action="store_true", help="print the required Kani version")
    if parser.parse_args().version:
        print(VERSION)
        return
    with ThreadPoolExecutor(max_workers=min(os.cpu_count() or 1, len(EXPECTED))) as pool:
        for name, result in zip(EXPECTED, pool.map(verify, EXPECTED)):
            print(result.stdout, end="")
            try:
                check(result.stdout, result.returncode, [name])
            except ValueError as error:
                sys.exit(f"{name} failed. {error}")
    print(f"Verified {len(EXPECTED)} harnesses and {sum(map(len, EXPECTED.values()))} witnesses.")


if __name__ == "__main__":
    main()
