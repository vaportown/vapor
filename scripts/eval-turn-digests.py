# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Emit synthetic helper requests or score their independently supplied responses."""

import argparse
import json
import sys
from pathlib import Path

CASES = Path(__file__).resolve().parents[1] / "examples/turn-digests/cases.json"
FIELDS = {"turn_summary", "chapter_title", "chapter_summary", "finalized_chapter", "starts_chapter", "outcome", "asks"}
OUTCOMES = {"done", "partial", "asked", "stuck", "failed", "answered"}
INSTRUCTION = (Path(__file__).resolve().parents[1] / "examples/turn-digests/instruction.txt").read_text().strip()


def requests(cases):
    for case in cases:
        yield {"id": case["id"], "instruction": INSTRUCTION,
               "input": {k: case[k] for k in ("turn", "previous_chapter", "current_chapter", "request", "response")}}


def line(text, words, chars):
    return (isinstance(text, str) and text.strip() and text.isprintable()
            and len(text.split()) <= words and len(text) <= chars)


def validate(output, case):
    if not isinstance(output, dict) or set(output) != FIELDS:
        raise ValueError("wrong output fields")
    if type(output["starts_chapter"]) is not bool or output["outcome"] not in OUTCOMES:
        raise ValueError("invalid classification")
    for field, words, chars in (("turn_summary", 40, 512), ("chapter_title", 12, 96), ("chapter_summary", 120, 2048)):
        if not line(output[field], words, chars):
            raise ValueError("invalid " + field)
    if output["chapter_title"].strip().casefold() == output["turn_summary"].strip().casefold():
        raise ValueError("the title repeats the latest turn")
    final = output["finalized_chapter"]
    if case["turn"] > 1 and output["starts_chapter"]:
        if (not isinstance(final, dict) or set(final) != {"title", "summary"}
                or not line(final["title"], 12, 96) or not line(final["summary"], 120, 2048)):
            raise ValueError("missing or invalid final chapter")
    elif final is not None:
        raise ValueError("no chapter to finalize")
    asks = output["asks"]
    if not isinstance(asks, list) or len(asks) > 4 or any(not line(a, 80, 512) or a not in case["response"] for a in asks):
        raise ValueError("an ask lacks evidence in the response")
    if bool(asks) != (output["outcome"] == "asked"):
        raise ValueError("decision status and quoted requests disagree")
    if len(asks) != len(set(asks)):
        raise ValueError("duplicate ask")


def evaluate(cases, responses):
    by_id = {case["id"]: case for case in cases}
    if not isinstance(responses, dict) or set(responses) != set(by_id):
        raise ValueError("supply exactly one response for every case")
    counts = {"turns": len(cases), "outcomes_correct": 0, "chapter_decisions": 0,
              "boundaries_correct": 0, "asks_matched": 0, "false_asks": 0, "missed_asks": 0}
    reading = {"turn_words": 0, "chapter_words": 0, "identical_pairs": 0, "visible_words": 0}
    failed = []
    for key, case in by_id.items():
        output, expected = responses[key], case["expected"]
        try:
            validate(output, case)
        except (ValueError, TypeError) as error:
            raise ValueError(f"{key}: invalid helper response") from error
        if case["turn"] == 1 and not output["starts_chapter"]:
            raise ValueError(f"{key}: first turn must open a chapter")
        # The compact reader shows a single copy of identical generated text.
        # Preserve punctuation, spelling and spacing when comparing the two.
        turn, chapter = output["turn_summary"], output["chapter_summary"]
        turn_words, chapter_words = len(turn.split()), len(chapter.split())
        reading["turn_words"] += turn_words
        reading["chapter_words"] += chapter_words
        reading["identical_pairs"] += turn == chapter
        reading["visible_words"] += turn_words + (0 if turn == chapter else chapter_words)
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
    return {**counts, "failed_cases": failed, "reading": reading}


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
