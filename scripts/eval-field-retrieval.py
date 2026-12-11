# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Sample a frozen local retrieval cohort or summarize its optional grades.

Sample and score read the same JSON envelope from stdin. Plan takes aggregate counts.
See docs/field-retrieval-grades.md.
The scorer never reads query text, document identifiers, excerpts or model credentials.
"""

import argparse
from collections import Counter
import hashlib
import json
import re
import sys


MAX_BYTES = 8 * 1024 * 1024
MAX_RECEIPTS = 10_000
USEFULNESS = ("helpful", "irrelevant", "misleading", "missing", "unsure")
EVIDENCE = ("supported", "partial", "unsupported", "unchecked")
OUTCOMES = ("accepted", "corrected", "failed")


def fields(record, names):
    if not isinstance(record, dict) or record.keys() != set(names):
        raise ValueError("missing or unexpected fields")


def opaque(value):
    if not isinstance(value, str) or not re.fullmatch("[a-f0-9]{32}", value):
        raise ValueError("expected a 128-bit lowercase hex identifier")
    return value


def integer(value, upper):
    if type(value) is not int or not 0 <= value <= upper:
        raise ValueError("integer outside its allowed range")
    return value


def unique_fields(pairs):
    record = {}
    for key, value in pairs:
        if key in record:
            raise ValueError("duplicate JSON field")
        record[key] = value
    return record


def sample_ids(ids, seed, size, domain=b"vapor.field.grade.v1"):
    # Random priority sampling without replacement. A fixed seed and cohort
    # produce the same invitations even after a restart or row reordering.
    prefix = domain + b"\x00" + bytes.fromhex(seed)
    def priority(receipt_id):
        return hashlib.sha256(prefix + bytes.fromhex(receipt_id)).digest(), receipt_id
    return sorted(ids, key=priority)[:size]


def invitation_plan(passes, previous_invited, previous_usable, target):
    # The planning window can cover many cohorts. The byte/row limit applies
    # to an individual JSON envelope, not to these aggregate counters.
    for n in (passes, previous_invited, previous_usable, target):
        if not 0 <= n <= 2**53 - 1:
            raise ValueError("planning counts must be nonnegative, exactly representable integers")
    if previous_usable > previous_invited or target == 0:
        raise ValueError("inconsistent grade counts or zero target")
    invitations = passes
    if previous_usable:
        invitations = min(passes, (target * previous_invited + previous_usable - 1) // previous_usable)
    expected = None
    reachable = False if passes < target else None
    if not passes:
        expected, reachable = 0, False
    elif previous_invited:
        expected = invitations * previous_usable / previous_invited
        reachable = passes * previous_usable >= target * previous_invited
    return {
        "forecast_eligible_passes": passes, "target_usable_grades": target,
        "planned_invitations": invitations, "fraction_of_passes": invitations / passes if passes else 0,
        "expected_usable_grades": expected,
        "target_reachable_at_observed_yield": reachable,
    }


def cohort_digest(data, receipts):
    frozen = {"version": data["version"], "seed": data["seed"], "sample_size": data["sample_size"],
              "receipts": [receipts[key] for key in sorted(receipts)]}
    encoded = json.dumps(frozen, sort_keys=True, separators=(",", ":")).encode("ascii")
    return hashlib.sha256(encoded).hexdigest()


def cohort(data):
    names = {"version", "seed", "sample_size", "receipts", "feedback"}
    if isinstance(data, dict) and "declined_ids" in data:
        names.add("declined_ids")
    fields(data, names)
    version = data["version"]
    if type(version) is not int or version not in (1, 2):
        raise ValueError("unsupported envelope version")
    seed = opaque(data["seed"])
    rows = data["receipts"]
    if not isinstance(rows, list) or len(rows) > MAX_RECEIPTS:
        raise ValueError("invalid receipt collection")
    size = integer(data["sample_size"], len(rows))
    receipts = {}
    by_pass = {}
    for row in rows:
        required = ("id", "result_count", "latency_ms", "cited", "task_outcome")
        fields(row, (*required, "pass_id") if version == 2 else required)
        key = opaque(row["id"])
        if key in receipts:
            raise ValueError("duplicate retrieval receipt")
        integer(row["result_count"], 100_000)
        integer(row["latency_ms"], 86_400_000)
        if row["cited"] is not None and type(row["cited"]) is not bool:
            raise ValueError("cited must be true, false or unknown")
        if row["cited"] is True and row["result_count"] == 0:
            raise ValueError("cannot cite a result from an empty retrieval")
        if row["task_outcome"] not in (*OUTCOMES, None):
            raise ValueError("invalid task outcome")
        receipts[key] = row
        if version == 2:
            by_pass.setdefault(opaque(row["pass_id"]), []).append(key)
    if version == 1:
        return receipts, sample_ids(receipts, seed, size), None
    integer(size, len(by_pass))
    chosen = sample_ids(by_pass, seed, size, b"vapor.field.grade.pass.v2")
    invited = [sample_ids(by_pass[p], seed, 1, b"vapor.field.grade.lookup.v2")[0] for p in chosen]
    return receipts, invited, len(by_pass)


def grades(feedback, invited, receipts):
    if not isinstance(feedback, list) or len(feedback) > len(invited):
        raise ValueError("invalid grade collection")
    eligible, seen = set(invited), set()
    for grade in feedback:
        fields(grade, ("id", "usefulness", "rank", "evidence"))
        key = opaque(grade["id"])
        if key not in eligible or key in seen:
            raise ValueError("grade is duplicated or outside the fixed sample")
        seen.add(key)
        if grade["usefulness"] not in USEFULNESS or grade["evidence"] not in EVIDENCE:
            raise ValueError("invalid grade label")
        rank = grade["rank"]
        if grade["evidence"] == "unchecked":
            if rank is not None:
                raise ValueError("an unchecked answer has no inspected rank")
        else:
            integer(rank, receipts[key]["result_count"])
            if rank == 0:
                raise ValueError("ranks start at one")
        yield grade


def distribution(values, vocabulary):
    counts = Counter(values)
    return {name: counts[name] for name in vocabulary}


def summarize(receipts, invited, feedback, declines):
    answers = list(grades(feedback, invited, receipts))
    if not isinstance(declines, list) or len(declines) > len(invited) - len(answers):
        raise ValueError("invalid declines")
    available = set(invited) - {g["id"] for g in answers}
    for value in declines:
        key = opaque(value)
        if key not in available:
            raise ValueError("decline is duplicated, graded or outside the sample")
        available.remove(key)
    utility = distribution((g["usefulness"] for g in answers), USEFULNESS)
    unknown = len(invited) - len(answers) + utility["unsure"]
    latency = sorted(r["latency_ms"] for r in receipts.values())
    checked = {}
    for answer in answers:
        if answer["rank"] is not None:
            checked.setdefault(answer["rank"], Counter())[answer["evidence"]] += 1
    def percentile(p):
        return latency[(len(latency) * p + 99) // 100 - 1] if latency else None
    return {
        "eligible": len(receipts), "sampled": len(invited), "answered": len(answers),
        "unsampled": len(receipts) - len(invited), "declined": len(declines),
        "no_recorded_response": len(available),
        "unanswered": len(invited) - len(answers), "usefulness": utility,
        "helpful_count_bounds_in_sample": [utility["helpful"], utility["helpful"] + unknown],
        "unranked_answers": sum(g["rank"] is None for g in answers),
        "evidence_at_named_rank": {rank: dict(counts) for rank, counts in checked.items()},
        "returned_passages": sum(r["result_count"] for r in receipts.values()),
        "citation_observed": sum(r["cited"] is True for r in receipts.values()),
        "citation_absent": sum(r["cited"] is False for r in receipts.values()),
        "citation_unknown": sum(r["cited"] is None for r in receipts.values()),
        "task_outcomes_per_retrieval": distribution(
            (r["task_outcome"] or "unknown" for r in receipts.values()), (*OUTCOMES, "unknown")
        ),
        "empty_results": sum(r["result_count"] == 0 for r in receipts.values()),
        "latency_ms": {"p50": percentile(50), "p95": percentile(95)},
    }


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    sub = cli.add_subparsers(dest="action", required=True)
    sub.add_parser("sample", help="freeze the cohort and emit its invitations")
    score = sub.add_parser("score", help="verify the frozen cohort and summarize responses")
    score.add_argument("--cohort", required=True, help="digest from the original sample")
    plan = sub.add_parser("plan", help="forecast invitations for personal tuning from last window's yield")
    for option in ("passes", "previous-invited", "previous-usable"):
        plan.add_argument("--" + option, required=True, type=int)
    plan.add_argument("--target", type=int, default=50)
    args = cli.parse_args()
    if args.action == "plan":
        try:
            result = invitation_plan(args.passes, args.previous_invited, args.previous_usable, args.target)
        except (ValueError, OverflowError):
            cli.error("Expected nonnegative counts, usable <= invited, and a positive target within numeric range.")
        print(json.dumps(result, sort_keys=True))
        return 0
    raw = sys.stdin.buffer.read(MAX_BYTES + 1)
    try:
        if len(raw) > MAX_BYTES:
            raise ValueError("envelope exceeds the byte limit")
        data = json.loads(raw, object_pairs_hook=unique_fields)
        receipts, invited, pass_count = cohort(data)
        digest = cohort_digest(data, receipts)
        declines = data.get("declined_ids", [])
        if args.action == "sample":
            if data["feedback"] != [] or declines != []:
                raise ValueError("sample before collecting feedback")
            result = {"eligible": len(receipts), "sampled_ids": invited}
        else:
            if args.cohort != digest:
                raise ValueError("cohort changed since invitations were issued")
            result = summarize(receipts, invited, data["feedback"], declines)
            if pass_count is not None:
                result["usable_pass_grades"] = result["answered"] - result["usefulness"]["unsure"]
        if pass_count is not None:
            result["eligible_passes"] = pass_count
            result["unsampled_passes"] = pass_count - len(invited)
            result["pass_sampling_fraction"] = [len(invited), pass_count] if pass_count else None
            if args.action == "sample":
                sizes = Counter(row["pass_id"] for row in receipts.values())
                result["lookup_sampling_fractions"] = {
                    key: [len(invited), pass_count * sizes[receipts[key]["pass_id"]]]
                    for key in invited
                }
        result["cohort_digest"] = digest
    except (ValueError, RecursionError):
        # Do not echo malformed input, which may contain private content.
        print("Invalid retrieval grade envelope. Check the documented schema and bounds.", file=sys.stderr)
        return 2
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
