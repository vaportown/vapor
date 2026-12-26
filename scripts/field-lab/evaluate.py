# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Compare the same decision queries with and without topic context and the model."""

from collections import defaultdict
import json
from statistics import median
import time

from retrieve import Index
from sample import HARBOR


def evaluate(sample, snapshot, queries, helper):
    expected = {r["topic"]: r["text"] for r in json.loads(HARBOR.read_text())["records"]
                if r["kind"] == "decision"}
    started = time.perf_counter()
    index = Index(snapshot, helper)
    if helper is not None and index.model is None:
        raise RuntimeError("The requested model could not embed this board.")
    at = snapshot["as_of"]
    print("Index", index.model or "text only", len(index.rows), "records,",
          round((time.perf_counter() - started) * 1000, 1), "ms")
    by_id = {r["id"]: r for r in index.rows}
    methods = ["literal", "ask", "tokens", "topics"] + (["hybrid"] if index.model else [])
    scores, timings = defaultdict(list), defaultdict(list)
    for case in queries:
        q, topic = case["q"], case["expected"]
        group = ("holdout" if case.get("holdout") else "development", case["category"])
        for method in methods:
            started = time.perf_counter()
            if method in ("literal", "ask"):
                rows = sample.run("find" if method == "literal" else "ask", q)["entries"]
            else:
                result = index.search(q, at, strategy=method)
                if method == "hybrid" and result["mode"] != "hybrid":
                    raise RuntimeError("The embedding helper dropped out during evaluation.")
                rows = [by_id[i] for i in result["ids"]]
            timings[method].append((time.perf_counter() - started) * 1000)
            rank = next((i for i, row in enumerate(rows, 1)
                         if row["kind"] == "decision" and row["topic"] == topic
                         and row["text"] == expected[topic] and not row["ended"]), 1000)
            for key in {group, (group[0], "all"), ("both", group[1]), ("both", "all")}:
                scores[(key, method)].append(rank)
    print("First result / first three / queries")
    print("Split and category".ljust(27), *(m.ljust(12) for m in methods))
    for key in sorted(set(k for k, _ in scores)):
        counts = []
        for method in methods:
            ranks = scores[(key, method)]
            counts.append(f"{ranks.count(1)}/{sum(r <= 3 for r in ranks)}/{len(ranks)}".ljust(12))
        print(" ".join(key).ljust(27), *counts)
    print("Literal and ask include CLI startup. Other searches use the in-memory index.")
    print("Median ms".ljust(27), *(f"{median(timings[m]):.2f}".ljust(12) for m in methods))
