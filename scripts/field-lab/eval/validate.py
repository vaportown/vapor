# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Validate the Harbor answer key before measuring retrieval. Run without a model."""

import json
from pathlib import Path


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def matches(words, row):
    return any(words in row.get(key, "").lower() for key in ("topic", "text", "file", "source"))


def validate(data):
    # [field.project] Fixture positions are one-based. A note on the same topic
    # can quote a replaced instruction without becoming the expected answer.
    rows = data["records"]
    current, reserved = {}, set()
    for i, row in enumerate(rows, 1):
        topic, kind = row["topic"], row["kind"]
        if kind == "decision":
            predecessor = row.get("replaces")
            check(predecessor is None or type(predecessor) is int, f"Invalid predecessor for record {i}")
            check(predecessor == current.get(topic), f"Wrong predecessor for record {i}")
            current[topic] = i
        else:
            check(kind in ("note", "work") and "replaces" not in row, f"Invalid record {i}")
            if kind == "work":
                check(row["file"] not in reserved, f"Duplicate reservation at record {i}")
                reserved.add(row["file"])

    # The current view must cross the 25-record page even without history.
    live = len(current) + len(reserved) + sum(r["kind"] == "note" for r in rows)
    check(reserved and live > 25, "Include active work and a second page of current entries")

    groups = {"exact", "paraphrase", "misleading"}
    splits, seen = {False: set(), True: set()}, set()
    for query in data["queries"]:
        topic, group = query["expected"], query["category"]
        words, holdout = query["q"].lower(), query.get("holdout", False)
        check(words.strip() and words not in seen, f"Empty or duplicate query for {topic}")
        check(topic in current and group in groups, f"Unknown target or category for {topic}")
        check(type(holdout) is bool, f"Invalid holdout label for {topic}")
        seen.add(words)
        splits[holdout].add((topic, group))
        answer = current[topic]
        hits = [name for name, i in current.items() if matches(words, rows[i - 1])]
        if group == "exact":
            check(hits == [topic], f"Expected one literal decision match for {topic}")
        else:
            check(not hits, f"Unexpected literal decision match for {topic}")
        if group == "misleading":
            old = rows[answer - 1].get("replaces")
            quoted = any(r["kind"] == "note" and r["topic"] == topic and words in r["text"].lower()
                         for r in rows[answer:])
            check(old and words in rows[old - 1]["text"].lower() and quoted,
                  f"Expected an old decision and a newer note quoting it for {topic}")

    for split in splits.values():
        check({group for _, group in split} == groups, "A split is missing a query category")
    topics = [{topic for topic, _ in split} for split in splits.values()]
    check(topics[0].isdisjoint(topics[1]), "A topic appears in both splits")
    check(set.union(*topics) == set(current), "A decision has no query")
    return current


if __name__ == "__main__":
    data = json.loads(Path(__file__).with_name("harbor.json").read_text(encoding="utf-8"))
    answers = validate(data)
    holdouts = sum(q.get("holdout", False) for q in data["queries"])
    print(f"{len(answers)} current decisions, {len(data['queries'])} queries, {holdouts} holdouts")
