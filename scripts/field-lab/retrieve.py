# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Rank current records from one board. All model input and output stays on the Mac."""

from collections import Counter
import math
import re


def words(text):
    return set(re.findall(r"\w+", text.lower().replace("_", " ")))


def unit(vector):
    norm = math.hypot(*vector)
    if not norm or not math.isfinite(norm):
        raise ValueError("Expected a finite vector with nonzero length.")
    return [v / norm for v in vector]


def vectors(helper, texts):
    if helper is None or not texts:
        return []
    try:
        rows = [unit(v) for v in helper.embed(texts)]
        if len(rows) == len(texts) and len({len(v) for v in rows}) == 1:
            return rows
    except Exception:
        # A provider failure is recoverable in the preview. Evaluation checks the mode.
        return []
    return []


def live(entry, at):
    return not entry["ended"] and (entry["expires"] is None or entry["expires"] > at)


class Index:
    def __init__(self, snapshot, helper=None):
        self.board = snapshot["board"]
        self.workspace = snapshot["workspace_id"]
        self.revision = snapshot["revision"]
        self.helper = helper
        self.rows = [r for r in snapshot["entries"] if live(r, snapshot["as_of"])]
        self.text = [[r["topic"].lower(), r["text"].lower(), (r["file"] or "").lower(),
                      (r["source"] or "").lower()] for r in self.rows]
        self.tokens = [words(" ".join(values[:3])) for values in self.text]
        counts = Counter(token for tokens in self.tokens for token in tokens)
        self.weight = {word: math.log((len(self.rows) + 1) / count) for word, count in counts.items()}
        self.embeddings = vectors(helper, [
            r["topic"].replace(".", " ") + ". " + r["text"] for r in self.rows
        ])
        self.model = helper.name if self.embeddings else None

    def search(self, query, at, *, strategy="hybrid"):
        query = query.strip().lower()
        if not query or len(query.encode()) > 512:
            raise ValueError("Enter a search up to 512 bytes.")
        tokens = words(query)
        weight = sum(self.weight.get(word, 0) for word in sorted(tokens))
        use_model = strategy == "hybrid" and self.model is not None
        if use_model:
            rows = vectors(self.helper, [query])
            use_model = bool(rows) and len(rows[0]) == len(self.embeddings[0])
        scores = {}
        for i, entry in enumerate(self.rows):
            if not live(entry, at):
                continue
            topic = entry["topic"]
            hits = self.tokens[i] & tokens
            lexical = sum(self.weight[t] for t in sorted(hits)) / weight if weight else 0
            exact = any(query in part for part in self.text[i])
            score = lexical
            if use_model:
                cosine = sum(v * w for v, w in zip(rows[0], self.embeddings[i]))
                score = 0.4 * lexical + 0.6 * max(0, cosine)
                if not hits and cosine < 0.45:
                    score = 0
            if exact:
                score += 2 if topic == query else 1
            if score > 0:
                scores[entry["id"]] = score

        # [field.project] A note may quote a rule that has been replaced. Bring
        # the current decision with the match, keeping the note available below.
        if strategy != "tokens":
            topics = {}
            for r in self.rows:
                if r["kind"] == "note" and r["id"] in scores:
                    topics[r["topic"]] = max(topics.get(r["topic"], 0), scores[r["id"]])
            for r in self.rows:
                if r["kind"] == "decision" and r["topic"] in topics:
                    scores[r["id"]] = max(scores.get(r["id"], 0), topics[r["topic"]])

        def order(row):
            return (-scores[row["id"]], row["kind"] != "decision", -row["at"])

        result = sorted((r for r in self.rows if r["id"] in scores), key=order)
        return dict(board=self.board, workspace_id=self.workspace, revision=self.revision,
                    mode="hybrid" if use_model else "lexical", ids=[r["id"] for r in result])
