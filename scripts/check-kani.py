#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Run all vapor-vt and vapor-core harnesses and check the pinned verifier's regular output."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import os
import re
import subprocess
import sys
import tempfile

VERSION = "0.68.0"
CRATES = ("vapor-vt", "vapor-core")
REPORT_HARNESS = "terminal_input::short_reports_cannot_hide_submit_or_cancel"
PREFIX_HARNESS = "terminal_input::prefix_stability_across_chunk_boundaries"
REFUSAL_HARNESS = "typed_input::kani_proofs::proof_refusal_blocks_all_unicode_control_layout_and_tag_chars"
CHECK_HARNESS = "typed_input::kani_proofs::proof_check_blocks_control_escape_layout_and_tag_bytes"
DOCK_HARNESS = "dock::kani_proofs::proof_a_region_ends_above_the_last_rows"
# Keep these expectations independent of source discovery. Moving a harness to
# another file cannot turn off verification. Renaming one requires review.
EXPECTED = {
    "approval::kani_proofs::proof_contains_single_active_subcommand_bytes_no_panic": (
        "accepted active subcommand", "rejected nonempty subcommand",
    ),
    "approval::kani_proofs::proof_active_subcommand_rejects_comments_quotes_and_missing_bytes": (
        "accepted subcommand with context",
        "comment line hides subcommand",
        "single quote hides subcommand",
    ),
    "approval::kani_proofs::proof_hides_text_blocks_bidi_and_control_keeps_printable_ascii": (
        "bidi override rejected",
        "control byte rejected",
        "printable ascii accepted",
    ),
    "approval::kani_proofs::proof_approval_navigation_and_once_choice_invariants": (
        "clear menu offers once choice",
        "unclear menu blocks once choice",
        "turn grant blocks once choice",
        "pointer moves down toward choice",
        "pointer moves up toward choice",
    ),
    "approval::kani_proofs::proof_leading_control_keyword_bounds": (
        "matched bang control keyword",
        "matched five-byte control keyword",
        "rejected non-keyword prefix",
    ),
    DOCK_HARNESS: (
        "a control with other marks", "a region that no terminal takes",
        "a region of the client's own", "a region cut at the last rows",
        "a number too large to count",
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
    "screen::kani_proofs::proof_mode_list_invariants": (
        "cursor mode at the last slot", "cursor mode past the last slot",
        "mode number too large",
    ),
    "screen::kani_proofs::proof_buffer_redraw_invariants": (
        "redrawn alternate screen", "redrawn primary screen",
    ),
    "screen::kani_proofs::proof_csi_cursor_moves_and_erases_invariants": (
        "cursor reaches corner", "full display erase command",
    ),
    "screen::kani_proofs::proof_ink_of_a_letter_invariants": (
        "a letter joins the part over a blank",
        "a letter joins the part after it over a blank",
    ),
    "screen::kani_proofs::proof_scrollback_cap_under_repeated_line_feeds": (
        "scrollback cap reached",
    ),
    REPORT_HARNESS: (
        "complete six-byte terminal report", "return after a report",
        "line feed after a report", "cancel after a report",
    ),
    PREFIX_HARNESS: (
        "plain key run extends across chunk boundary",
        "report boundary stable under trailing bytes",
        "pointer boundary stable under trailing bytes",
        "escape key boundary stable under trailing bytes",
        "buffered prefix completes as terminal report",
        "buffered prefix completes as six-byte pointer",
        "buffered prefix stays incomplete after second chunk",
    ),
    REFUSAL_HARNESS: (
        "esc refused", "c1 csi refused", "bidi override refused",
        "tag char refused", "ordinary text accepted",
    ),
    CHECK_HARNESS: (
        "csi escape refused", "osc escape refused", "cr or lf refused by check",
        "layout control refused", "hidden tag refused",
        "ordinary utf8 line accepted", "tab accepted by check",
    ),
}


PREFIX_ASSERTIONS = {
    "consumed > 0 && consumed <= split",
    "full_first.is_some()",
    "kind == TerminalInput::Keys",
    "full_kind == TerminalInput::Keys",
    "full_consumed >= consumed",
    "full_kind == kind",
    "full_consumed == consumed",
    "split == 0 || prefix[0] == 0x1b",
}

REFUSAL_ASSERTIONS = {
    "is_control == (res == Some(TypedTextRefused::Control))",
    "is_layout == (res == Some(TypedTextRefused::Layout))",
    "is_tag == (res == Some(TypedTextRefused::HiddenTag))",
    "(!is_control && !is_layout && !is_tag) == res.is_none()",
}

CHECK_ASSERTIONS = {
    r"b != 0x1b && b != b'\r' && b != b'\n' && b != 0x7f",
    r"b >= 0x20 || b == b'\t'",
    "cp == 0x09 || cp >= 0x20",
    "!(0x7F..=0x9F).contains(&cp)",
    "!(0x2028..=0x202E).contains(&cp)",
    "!(0x2066..=0x206F).contains(&cp)",
    "!(0xFFF9..=0xFFFB).contains(&cp)",
    "!(0xE0000..=0xE007F).contains(&cp)",
}

DOCK_ASSERTIONS = {
    "1 <= top && top < bottom", "bottom <= last", "bottom == last || bottom == end",
}


def crate_for(name):
    return "vapor-core" if name.startswith("typed_input::") else "vapor-vt"


SCREEN_ASSERTIONS = {
    "screen.rows() == rows", "screen.cols() == cols", "screen.grid().len() == rows",
    "row.len() == cols", "screen.scrollback_len() <= max_scrollback", "r < rows", "c < cols",
    "row[0] != WIDE_END", "state.marks.iter().all(|(col, _)| *col < cols)",
}

APPROVAL_ASSERTIONS = {
    "approval::kani_proofs::proof_active_subcommand_rejects_comments_quotes_and_missing_bytes": (
        "!found || s_len > 0",
        "!found || s_len <= f_len",
        "!(single_line_comment && found)",
        "!(unclosed_single_quote && sub_unquoted && found)",
        "!found || has_slice",
    ),
    "approval::kani_proofs::proof_hides_text_blocks_bidi_and_control_keeps_printable_ascii": (
        "!printable_or_tab_nl || !hidden",
        "!bidi || hidden",
        "!zero_width || hidden",
        "!bad_c0 || hidden",
    ),
    "approval::kani_proofs::proof_approval_navigation_and_once_choice_invariants": (
        "req.unclear.is_none() || once.is_none()",
        "!has_codex_ctx || !turn_grant || once.is_none()",
        "has_shortcut || (step == FolderStep::Confirm) == (selected == approve_once)",
        "choice_count == 0 || reject_idx < choice_count",
        "choice_count > 0 || reject_idx == 0",
    ),
    "approval::kani_proofs::proof_leading_control_keyword_bounds": (
        "kw_len > 0 && kw_len < len",
        r"matches!(buf[kw_len], b' ' | b'\t')",
    ),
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
        elif name == PREFIX_HARNESS:
            required = {(name, f"assertion failed: {expr}") for expr in PREFIX_ASSERTIONS}
        elif name == REFUSAL_HARNESS:
            required = {(name, f"assertion failed: {expr}") for expr in REFUSAL_ASSERTIONS}
        elif name == CHECK_HARNESS:
            required = {(name, f"assertion failed: {expr}") for expr in CHECK_ASSERTIONS}
        elif name == DOCK_HARNESS:
            required = {(name, f"assertion failed: {expr}") for expr in DOCK_ASSERTIONS}
        elif name in APPROVAL_ASSERTIONS:
            required = {(name, f"assertion failed: {expr}") for expr in APPROVAL_ASSERTIONS[name]}
            if name == "approval::kani_proofs::proof_active_subcommand_rejects_comments_quotes_and_missing_bytes":
                if not any(owner == "approval::contains_single_active_subcommand_bytes"
                           for owner, _ in assertions):
                    raise ValueError(f"{name} has no successful subcommand checks")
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
            ["cargo", "kani", "-p", crate_for(name), "--output-format", "regular", "--harness", name, "--exact"],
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
