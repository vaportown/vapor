# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Emit synthetic helper requests or score their independently supplied responses."""

import argparse
import json
import sys
from pathlib import Path

CASES = Path(__file__).resolve().parents[1] / "examples/turn-digests/cases.json"
FIELDS = {"turn_summary", "chapter_summary", "starts_chapter", "outcome", "asks"}
OUTCOMES = {"done", "partial", "asked", "stuck", "failed", "answered"}
INSTRUCTION = """Summarize this completed turn in one short line (up to 40 words).
Decide whether the turn starts a new chapter by the objective it advances.
A continuation on another provider can advance the same objective. Return the
running summary for the chapter this turn belongs to (up to 120 words). Keep
the latest completed chapter separate from the chapter in progress.
Use done for a completed task, partial for progress, asked for a decision from
the person, stuck for a blocker, failed for an unsuccessful attempt, or answered
when the task was to answer a question. In asks, copy the exact question text
from the response for each outstanding decision that needs the person. A retry
already queued by Vapor needs no answer. Return one JSON object with turn_summary
and chapter_summary as strings, starts_chapter as a boolean, outcome as a string,
and asks as a list of quoted strings."""


def requests(cases):
    for case in cases:
        yield {"id": case["id"], "instruction": INSTRUCTION,
               "input": {k: case[k] for k in ("turn", "previous_chapter", "current_chapter", "request", "response")}}


def validate(output, case):
    if not isinstance(output, dict) or set(output) != FIELDS:
        raise ValueError("wrong output fields")
    if type(output["starts_chapter"]) is not bool or output["outcome"] not in OUTCOMES:
        raise ValueError("invalid classification")
    for field, words, chars in (("turn_summary", 40, 512), ("chapter_summary", 120, 2048)):
        text = output[field]
        if not isinstance(text, str) or not text.strip() or not text.isprintable() or len(text.split()) > words or len(text) > chars:
            raise ValueError("invalid " + field)
    asks = output["asks"]
    if not isinstance(asks, list) or any(not isinstance(a, str) or not a.strip() or a not in case["response"] for a in asks):
        raise ValueError("an ask lacks evidence in the response")
    if len(asks) != len(set(asks)):
        raise ValueError("duplicate ask")


def evaluate(cases, responses):
    by_id = {case["id"]: case for case in cases}
    if not isinstance(responses, dict) or set(responses) != set(by_id):
        raise ValueError("supply exactly one response for every case")
    counts = {"turns": len(cases), "outcomes_correct": 0, "chapter_decisions": 0,
              "boundaries_correct": 0, "asks_matched": 0, "false_asks": 0, "missed_asks": 0}
    failed = []
    for key, case in by_id.items():
        output, expected = responses[key], case["expected"]
        try:
            validate(output, case)
        except (ValueError, TypeError) as error:
            raise ValueError(f"{key}: invalid helper response") from error
        if case["turn"] == 1 and not output["starts_chapter"]:
            raise ValueError(f"{key}: first turn must open a chapter")
        outcome = output["outcome"] == expected["outcome"]
        boundary = output["starts_chapter"] == expected["starts_chapter"]
        counts["outcomes_correct"] += outcome
        if case["turn"] != 1:
            counts["chapter_decisions"] += 1
            counts["boundaries_correct"] += boundary
        actual, wanted = set(output["asks"]), set(expected["asks"])
        counts["asks_matched"] += len(actual & wanted)
        counts["false_asks"] += len(actual - wanted)
        counts["missed_asks"] += len(wanted - actual)
        if not outcome or not boundary or actual != wanted:
            failed.append(key)
    return {**counts, "failed_cases": failed}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    sub = cli.add_subparsers(dest="command", required=True)
    sub.add_parser("requests")
    sub.add_parser("score", help="read the ID-to-output JSON object from standard input")
    args = cli.parse_args()
    cases = json.loads(CASES.read_text())
    if args.command == "requests":
        print(json.dumps(list(requests(cases)), indent=2))
        return 0
    try:
        data = sys.stdin.buffer.read(256 * 1024 + 1)
        if len(data) > 256 * 1024:
            raise ValueError("response set exceeds 256 KiB")
        def unique(pairs):
            result = {}
            for key, value in pairs:
                if key in result:
                    raise ValueError("duplicate key in response set")
                result[key] = value
            return result
        result = evaluate(cases, json.loads(data, object_pairs_hook=unique))
    except (ValueError, UnicodeError, RecursionError) as error:
        print(f"Invalid evaluation input: {error}", file=sys.stderr)
        return 2
    print(json.dumps(result, indent=2))
    return int(bool(result["failed_cases"]))


if __name__ == "__main__":
    sys.exit(main())
