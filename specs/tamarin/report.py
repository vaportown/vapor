# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Require a complete, successful Tamarin 1.12 report for each theory."""

from pathlib import Path
import re
import sys


# Review these separately from the theories and --prove arguments. Tamarin
# lists *every* lemma, including unselected lemmas as "analysis incomplete".
JOIN_SECURITY = (
    "relay_key_never_added", "add_needs_both_confirmations",
    "joined_agrees_with_approver", "epoch_key_secret",
)
JOIN_RUNS = ("join_possible", "join_possible_qr")
LEMMA_KINDS = {
    "join": {"all-traces": JOIN_SECURITY, "exists-trace": JOIN_RUNS},
    "group": {
        "all-traces": (
            "recovery_held_genuine", "added_device_genuine", "no_member_without_a_person",
            "recovery_key_not_swapped", "removed_cannot_read_new_epoch",
        ),
        "exists-trace": (
            "removal_possible", "rotation_possible", "recovery_join_possible", "puppet_added_possible",
        ),
    },
    "recovery": {
        "all-traces": (
            "confirm_after_own_wait", "confirm_by_member_before", "post_proposal_device_never_confirms",
            "ended_never_confirmed", "proof_needs_recovery_key", "proof_not_replayed", "proof_only_refound",
            "no_confusion_refound", "no_confusion_cosig", "no_confusion_proof", "no_confusion_read",
            "no_confusion_confirm", "no_confusion_item",
        ),
        "exists-trace": (
            "person_change_possible", "thief_change_possible", "item_possible",
            "removed_read_possible", "proof_read_then_refound",
        ),
    },
}

# File stem -> (CI slice, base theory, selected names). Each mutant has its
# own counterexample obligation, even when two target the same lemma.
PROOFS = {
    "join": ("join", "join", JOIN_SECURITY),
    "join-noeq": ("join", "join", JOIN_RUNS),
    "group": ("group", "group", None),
    "recovery": ("recovery", "recovery", None),
}
MUTANTS = {
    "join-no-commit": ("mutants-join", "join", ("relay_key_never_added", "add_needs_both_confirmations")),
    "join-no-mac": ("mutants-join", "join", ("relay_key_never_added",)),
    "join-no-verify": ("mutants-join", "join", ("joined_agrees_with_approver",)),
    "join-clear-epoch": ("mutants-join", "join", ("epoch_key_secret",)),
    "group-no-verify": ("mutants-join", "group", ("no_member_without_a_person",)),
    "group-seal-puppet": ("mutants-seal", "group", ("removed_cannot_read_new_epoch",)),
    "group-rotate-member": ("mutants-rotate", "group", ("recovery_key_not_swapped",)),
    "rec-no-member": ("recovery", "recovery", ("confirm_by_member_before",)),
    "rec-late-member": ("recovery", "recovery", ("post_proposal_device_never_confirms",)),
    "rec-no-wait": ("recovery", "recovery", ("confirm_after_own_wait",)),
    "rec-refound-keeps": ("recovery", "recovery", ("ended_never_confirmed",)),
    "rec-read-consumes": ("recovery", "recovery", ("proof_read_then_refound",)),
    "rec-nonce": ("recovery", "recovery", ("proof_not_replayed",)),
    "rec-no-proof-check": ("recovery", "recovery", ("proof_needs_recovery_key",)),
    "rec-write": ("recovery", "recovery", ("proof_only_refound",)),
    "rec-proof-untagged": ("recovery", "recovery", ("no_confusion_refound",)),
    "rec-read-untagged": ("recovery", "recovery", ("no_confusion_confirm",)),
    "rec-item-untagged": ("recovery", "recovery", ("no_confusion_confirm",)),
    "rec-item-group": ("recovery", "recovery", ("no_confusion_item",)),
}
CASES = {**PROOFS, **MUTANTS}


def check_set(slice_name, checked):
    expected = sorted(
        name for name, (group, _, _) in CASES.items()
        if slice_name in ("all", group) or (slice_name == "mutants" and group.startswith("mutants-"))
    )
    if not expected or sorted(checked) != expected:
        raise ValueError(f"expected runs {expected}, got {checked}")


def expected_rows(name):
    if name not in CASES:
        raise ValueError(f"unregistered theory {name}")
    _, base, selected = CASES[name]
    rows = {}
    for kind, lemmas in LEMMA_KINDS[base].items():
        for lemma in lemmas:
            if selected is not None and lemma not in selected:
                result = "analysis incomplete"
            elif name in PROOFS:
                result = "verified"
            else:
                result = "falsified - " + ("found trace" if kind == "all-traces" else "no trace found")
            if lemma in rows:
                raise ValueError(f"duplicate lemma in contract {lemma}")
            rows[lemma] = (kind, result)
    if selected is not None and (not selected or not set(selected) <= rows.keys()):
        raise ValueError(f"invalid selection {selected}")
    return rows


def check_report(theory, output, exit_code):
    if exit_code != 0:
        raise ValueError(f"Tamarin exited with status {exit_code}")
    if re.search(r"wellformedness checks? failed", output, re.IGNORECASE):
        raise ValueError("wellformedness check failed")
    header = "summary of summaries:"
    if output.count(header) != 1:
        raise ValueError("expected exactly one summary")
    lines = [s.strip() for s in output.split(header)[1].splitlines() if s.strip()]
    if len(lines) < 4 or lines[0] != f"analyzed: {theory}" or not re.fullmatch(
        r"processing time: \d+(?:\.\d+)?s", lines[1]
    ) or lines[-1] != "=" * 78:
        raise ValueError("malformed, truncated or misattributed summary")
    remaining = expected_rows(Path(theory).stem)
    for line in lines[2:-1]:
        match = re.fullmatch(r"(\w+) \((all-traces|exists-trace)\): (.+) \(\d+ steps\)", line)
        if not match:
            raise ValueError(f"malformed result {line!r}")
        lemma, kind, result = match.groups()
        expected = remaining.pop(lemma, None)
        if expected is None:
            raise ValueError(f"duplicate or unexpected lemma {lemma}")
        if expected != (kind, result):
            raise ValueError(f"expected {lemma} {expected}, got {line!r}")
    if remaining:
        raise ValueError(f"missing results for {sorted(remaining)}")


if __name__ == "__main__":
    try:
        if sys.argv[1] == "--check-set":
            check_set(sys.argv[2], sys.argv[3:])
        else:
            theory, output, code = sys.argv[1:]
            check_report(theory, Path(output).read_text(), int(code))
    except ValueError as error:
        sys.exit(f"{sys.argv[1]}: {error}")
