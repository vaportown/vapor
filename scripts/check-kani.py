#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Run all vapor-vt harnesses and check the pinned verifier's regular output."""

import argparse
from collections import Counter
import re
import subprocess
import sys

VERSION = "0.68.0"
# Keep these expectations independent of source discovery. Moving a harness to
# another file cannot turn off verification. Renaming one requires review.
EXPECTED = {
    "approval::kani_proofs::proof_contains_single_active_subcommand_bytes_no_panic": (
        "accepted active subcommand", "rejected nonempty subcommand",
    ),
    "screen::kani_proofs::proof_arbitrary_byte_feed_invariants": (
        "byte input advances epoch",
    ),
    "screen::kani_proofs::proof_csi_cursor_moves_and_erases_invariants": (
        "cursor reaches corner", "full display erase command",
    ),
    "screen::kani_proofs::proof_scrollback_cap_under_repeated_line_feeds": (
        "scrollback cap reached",
    ),
}


SCREEN_ASSERTIONS = {
    "screen.rows() == rows", "screen.cols() == cols", "screen.grid().len() == rows",
    "row.len() == cols", "screen.scrollback_len() <= max_scrollback", "r < rows", "c < cols",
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
        if number != str(index) or status not in allowed:
            raise ValueError(f"{name} expected check {index}, got {number}: {prop} {status}")
        counts[status] += 1
    unreachable = counts["UNREACHABLE"]
    total = counts["SUCCESS"] + unreachable
    expected = f"0 of {total} failed" + (f" ({unreachable} unreachable)" if unreachable else "")
    if not total or re.findall(r"^ \*\* (.* failed.*)$", body, re.M) != [expected]:
        raise ValueError(f"{name} expected one summary with {expected}")


def check(report, status):
    if status != 0:
        raise ValueError(f"cargo kani exited {status}")
    report = re.sub(r"\x1b\[[0-9;]*m", "", report)
    if re.findall(r"^Kani Rust Verifier (.+)$", report, re.M) != [f"{VERSION} (cargo plugin)"]:
        raise ValueError(f"expected Kani {VERSION}")
    count = len(EXPECTED)
    summary = f"Complete - {count} successfully verified harnesses, 0 failures, {count} total."
    if not report.rstrip().endswith(summary) or report.count("Complete - ") != 1:
        raise ValueError("missing or conflicting Kani summary")

    blocks = re.split(r"^Checking harness (.+?)\.\.\.$", report, flags=re.M)
    names = blocks[1::2]
    if Counter(names) != Counter(EXPECTED.keys()):
        raise ValueError(f"expected each protected harness exactly once, got {names}")
    for name, body in zip(names, blocks[2::2]):
        if re.findall(r"^VERIFICATION:- (.+)$", body, re.M) != ["SUCCESSFUL"]:
            raise ValueError(f"{name} has no unique success")
        check_totals(name, body)
        assertions = re.findall(
            r'^Check \d+: (\S+)\.assertion\.\d+\n\s*- Status: SUCCESS\n'
            r'\s*- Description: "(.*)"$', body, re.M,
        )
        if name.startswith("screen::"):
            required = {("screen::kani_proofs::assert_invariants", f"assertion failed: {expr}")
                        for expr in SCREEN_ASSERTIONS}
            required.add((name, "assertion failed: screen.screen_epoch >= prev_epoch"))
            if not required.issubset(assertions):
                raise ValueError(f"{name} missing successful checks: {required.difference(assertions)}")
        elif not any(owner == "approval::contains_single_active_subcommand_bytes"
                     for owner, _ in assertions):
            raise ValueError(f"{name} has no successful subcommand checks")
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", action="store_true", help="print the required Kani version")
    if parser.parse_args().version:
        print(VERSION)
        return
    result = subprocess.run(
        ["cargo", "kani", "-p", "vapor-vt", "--output-format", "regular"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=1100,
    )
    print(result.stdout, end="")
    try:
        check(result.stdout, result.returncode)
    except ValueError as error:
        sys.exit(str(error))
    print(f"Verified {len(EXPECTED)} harnesses and {sum(map(len, EXPECTED.values()))} witnesses.")


if __name__ == "__main__":
    main()
