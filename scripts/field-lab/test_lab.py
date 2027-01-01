# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Run offline. Set FIELD_BIN to include the standalone CLI checks."""

import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from eval.validate import validate
from lab import offline, run
from retrieve import Index
from sample import HARBOR, HERE, Sample, write_snapshot
from test_bench_fuel import BenchFuelTest  # noqa: F401 - executed by unittest.main()
from test_coordination import Coordination  # noqa: F401 - executed by unittest.main()

BINARY = Path(os.environ.get("FIELD_BIN", HERE.parents[1] / "target/debug/vapor-field"))
FIXTURE = json.loads(HARBOR.read_text())


def board():
    def row(key, kind, text, **changes):
        return dict({"id": key, "kind": kind, "topic": "upload.retry", "text": text,
                     "file": None, "source": None, "at": 5, "ended": None, "expires": None}, **changes)

    return dict(workspace_id="personal", board="harbor", revision=4, as_of=10, entries=[
        row("note", "note", "The old plan said to retry immediately.", at=9),
        row("old", "decision", "Retry immediately.", ended=6),
        row("new", "decision", "Wait for the lock.", at=6, replaces="old"),
        row("job", "work", "Investigate delays.", expires=11, topic="investigation"),
    ])


class Lab(unittest.TestCase):
    def test_fixture_rejects_an_interrupted_seed_and_a_wrong_replacement(self):
        validate(FIXTURE)
        rows = FIXTURE["records"]
        with self.assertRaises(ValueError):
            validate(dict(FIXTURE, records=rows[:25]))
        with self.assertRaises(ValueError):
            validate(dict(FIXTURE, records=rows + [rows[0]]))

    def test_quoted_rule_returns_current_decision_and_note(self):
        # [field.project] The quote can match literally after the decision changes.
        index = Index(board())
        self.assertEqual(index.search("retry immediately", 10)["ids"], ["new", "note"])
        self.assertEqual(index.search("delays", 10)["ids"], ["job"])
        self.assertEqual(index.search("delays", 11)["ids"], [])
        for query in ("  ", "é" * 257):
            with self.assertRaises(ValueError):
                index.search(query, 10)

    def test_invalid_model_results_fall_back_to_text(self):
        helper = Mock()
        helper.name = "fixture"
        expected = Index(board()).search("lock", 10)
        helper.embed.side_effect = [[[1], [1, 0], [0, 1]]]
        self.assertEqual(Index(board(), helper).search("lock", 10), expected)
        helper.embed.side_effect = [[[1, 0], [0, 1], [1, 0]], [[0, 1]]]
        match = Index(board(), helper).search("mutex", 10)
        self.assertEqual((match["mode"], match["ids"]), ("hybrid", ["new"]))
        for invalid in ([[0, 0]], [[float("nan"), 1]], [[1]], [], FileNotFoundError()):
            helper.embed.side_effect = [[[1, 0]] * 3, invalid]
            index = Index(board(), helper)
            self.assertEqual(index.model, helper.name)
            self.assertEqual(index.search("lock", 10), expected)

    def test_missing_model_preserves_ask_results(self):
        with tempfile.TemporaryDirectory() as base:
            argv = ["lab", "--binary", sys.executable, "--model", base, "ask", "lock"]
            with (patch.object(sys, "argv", argv), patch.object(Sample, "seed"),
                  patch.object(Sample, "export", return_value=board()),
                  patch("sys.stdout", new_callable=io.StringIO) as out, patch("sys.stderr")):
                run()
            answer = json.loads(out.getvalue())
            self.assertEqual((answer["mode"], answer["revision"]), ("lexical", board()["revision"]))
            self.assertEqual(answer["entries"][0]["id"], "new")

    def test_provider_failure_does_not_hide_the_decision(self):
        with tempfile.TemporaryDirectory() as base:
            argv = ["lab", "--binary", sys.executable, "--model", base, "ask", "lock"]
            with (patch.object(sys, "argv", argv), patch.object(Sample, "seed"),
                  patch.object(Sample, "export", return_value=board()),
                  patch("model.minilm.MiniLM", side_effect=AttributeError("Tokenizer API changed")),
                  patch("sys.stdout", new_callable=io.StringIO) as out, patch("sys.stderr")):
                run()
            self.assertEqual(json.loads(out.getvalue())["entries"][0]["id"], "new")

    def test_interruption_preserves_last_snapshot(self):
        with tempfile.TemporaryDirectory() as base:
            path = Path(base) / "field.json"
            write_snapshot(path, board())
            with patch("sample.os.replace", side_effect=InterruptedError), self.assertRaises(InterruptedError):
                write_snapshot(path, {"entries": []})
            self.assertEqual(json.loads(path.read_text()), board())
            self.assertEqual(list(path.parent.iterdir()), [path])

    def test_offline_copy_round_trips_quoted_text(self):
        data = board()
        data["entries"][0]["text"] = "The closing tag is </script>."
        page = offline(data)
        self.assertNotIn('src="app.js"', page)
        self.assertNotIn('href="style.css"', page)
        payload = page.split("window.FIELD_SNAPSHOT = ", 1)[1].split("</script>", 1)[0]
        self.assertEqual(json.JSONDecoder().raw_decode(payload)[0], data)

    @unittest.skipUnless(BINARY.is_file(), "Set FIELD_BIN to the standalone executable")
    def test_export_isolates_projects_and_keeps_stable_ids_across_retries(self):
        with tempfile.TemporaryDirectory() as base:
            # The temporary directory itself can be inside a different checkout.
            (Path(base) / ".git").mkdir()
            sample = Sample(base, BINARY)
            other = sample.root / "other"
            other.mkdir()
            sample.run("--as", "ada", "decide", "upload.retry", "Other project.", folder=other)
            sample.seed(FIXTURE["records"])
            before = sample.export()
            rows = {r["id"]: r for r in before["entries"]}
            self.assertEqual(len(rows), len(FIXTURE["records"]))
            self.assertEqual(before["revision"], len(rows))
            self.assertNotIn("Other project.", json.dumps(before))
            self.assertNotIn(str(sample.root), json.dumps(before))
            for r in rows.values():
                if r["replaces"]:
                    self.assertEqual(rows[r["replaces"]]["topic"], r["topic"])
                    self.assertIsNotNone(rows[r["replaces"]]["ended"])
            note = ("--as", "ada", "note", "upload.retry", "Repeat after a lost response.")
            first = sample.run(*note)
            written = sample.export()
            self.assertEqual(written["revision"], before["revision"] + 1)
            self.assertEqual(sample.run(*note), first)
            after = sample.export()
            self.assertEqual(after["revision"], written["revision"])
            self.assertEqual(after["board"], before["board"])
            self.assertEqual(after["entries"][1:], before["entries"])
            # [field.project] An extension changes the saved view, even in
            # the same second. A lost reply must not change it twice.
            job = sample.run("--as", "ada", "work", "repair", "Fix it.", "--file", "new.rs")
            held = sample.export()
            args = ("--as", "ada", "renew", f'{job["entries"][0]["id"]}:1', "--key", "round-1")
            sample.run(*args)
            self.assertTrue(sample.run(*args)["replayed"])
            renewed = sample.export()
            self.assertEqual(renewed["revision"], held["revision"] + 1)
            self.assertEqual(renewed["entries"][0]["id"], held["entries"][0]["id"])


if __name__ == "__main__":
    unittest.main()
