# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Exercise both sides of the standalone Field wire format on disposable boards."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

BINARY = Path(os.environ.get("FIELD_BIN", Path(__file__).resolve().parents[2] /
                             "target/debug/vapor-field")).resolve()


@unittest.skipUnless(BINARY.is_file(), "set FIELD_BIN to a built vapor-field")
class Coordination(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name) / "project"
        (self.folder / ".git").mkdir(parents=True)
        self.env = {"HOME": tmp.name, "PATH": os.defpath}

    def call(self, *args, name=None, error=False, **env):
        cmd = [BINARY, *(["--as", name] if name else []), *args, "--json"]
        result = subprocess.run(cmd, cwd=self.folder, env={**self.env, **env},
                                capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, int(error), result.stderr or result.stdout)
        if error:
            self.assertFalse(result.stdout)
            message = json.loads(result.stderr)
            self.assertTrue(message["error"])
            return message
        return json.loads(result.stdout)

    def test_lost_reply_retry_and_late_finish(self):
        # [field.project] Discard the first response and start another client.
        request = ["work", "parser", "Edit the parser", "--file", "a", "--file", "b",
                   "--key", "lease-1", "--worker", "parser-review"]
        self.call(*request, name="team")
        lease = self.call(*request, name="team")
        self.assertTrue(lease["replayed"])
        self.assertEqual([e["worker"] for e in lease["entries"]], ["parser-review"] * 2)
        ids = [e["id"] for e in lease["entries"]]
        first = [f"{n}:1" for n in ids]
        second = [f"{n}:2" for n in ids]
        renewed = self.call("renew", *first, "--key", "r1", name="team")
        self.assertEqual([e["revision"] for e in renewed["entries"]], [2, 2])
        self.assertTrue(self.call("renew", *first, "--key", "r1", name="team")["replayed"])
        late = self.call("done", str(ids[0]), name="team", error=True)
        self.assertEqual(late["conflicts"][0]["kind"], "stale")
        self.assertEqual(len(self.call("status")["entries"]), 2)
        self.call("done", *second, "--key", "end", name="team")
        self.assertTrue(self.call("done", *second, "--key", "end", name="team")["replayed"])
        self.assertFalse(self.call("status")["entries"])
        old = self.call(*request, name="team", error=True)
        self.assertTrue(old["replayed"] and all(e["ended"] for e in old["entries"]))

    def test_a_receipt_after_handoff_cannot_grant_the_old_set(self):
        # [field.project] Only one of two files has changed hands. Both
        # requesting the work and extending it need all files to be active.
        request = ["work", "lint", "Check both", "--file", "a", "--file", "b", "--key", "w"]
        first, second = self.call(*request, name="ada")["entries"]
        renew = ["renew", f"{first['id']}:1", f"{second['id']}:1", "--key", "r"]
        self.call(*renew, name="ada")
        release = ["done", f"{first['id']}:2", "--key", "d"]
        self.call(*release, name="ada")
        self.call("work", "next", "Test a", "--file", "a", name="ben")
        for command in (request, renew):
            stale = self.call(*command, name="ada", error=True)
            self.assertTrue(stale["replayed"])
            conflict, = stale["conflicts"]
            self.assertEqual((conflict["kind"], conflict["id"]), ("ended", first["id"]))
            old, held = stale["entries"]
            self.assertTrue(old["ended"])
            self.assertIsNone(held["ended"])
        self.assertTrue(self.call(*release, name="ada")["replayed"])
        current = self.call("status")["entries"]
        self.assertEqual({e["file"]: e["session"] for e in current}, {"a":"local:ben", "b":"local:ada"})

    def test_contention_cannot_split_a_set(self):
        self.call("status")

        def claim(n):
            files = ["a", "b"] if n % 2 else ["b", "a"]
            return subprocess.run(
                [BINARY, "--as", f"agent-{n}", "work", "common", "Change two files",
                 "--file", files[0], "--file", files[1], "--json"],
                cwd=self.folder, env=self.env, capture_output=True, text=True, timeout=15)

        with ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(claim, range(8)))
        self.assertEqual(sorted(r.returncode for r in results), [0] + [1] * 7)
        for r in results:
            if r.returncode:
                self.assertEqual(len(json.loads(r.stderr)["conflicts"]), 2)
        self.call("work", "more", "One new file", "--file", "c", "--file", "a",
                  name="late", error=True)
        entries = self.call("status", "--kind", "work")["entries"]
        self.assertEqual(sorted(e["file"] for e in entries), ["a", "b"])
        self.assertEqual(len({e["session"] for e in entries}), 1)

    def test_status_delta_and_page_scope(self):
        # [field.project] Keep a cursor only after every page.
        files = [f"src/{i}" for i in range(28)]
        self.call("work", "batch", "Implement", *(part for f in files for part in ("--file", f)),
                  name="editor")
        first = self.call("status")
        self.assertIsNone(first["status"]["cursor"])
        second = self.call("status", "--next", first["status"]["next"])
        self.assertEqual(len({e["id"] for b in (first, second) for e in b["entries"]}), 28)
        cursor = second["status"]["cursor"]
        self.assertFalse(self.call("status", "--after", cursor)["entries"])
        self.call("status", "--after", cursor, "--file", files[0], error=True)
        n = first["entries"][0]["id"]
        self.call("done", str(n), name="editor")
        self.call("note", "checks", "Ready for review", name="reviewer")
        delta = self.call("status", "--after", cursor)
        self.assertEqual(delta["status"]["removed"], [n])
        self.assertEqual([e["kind"] for e in delta["entries"]], ["note"])

    def test_reply_bytes_include_the_project_and_escaped_conflict(self):
        # [field.project] Compare with the complete JSON replies, excluding
        # stdout's trailing newline. Reading the count must leave it unchanged.
        replies = [
            self.call("find", "--file", "missing.rs"),
            self.call("work", "edit", 'Keep "café" in the file.', "--file", "a", name="ada"),
            self.call("work", "edit", "Same path", "--file", "a", name="ben", error=True),
        ]
        page = self.call("status", "--file", "a")
        replies.extend([page, self.call("status", "--file", "a", "--after", page["status"]["cursor"])])
        counts = self.call("stats")["stats"]["total"]
        self.assertEqual(counts["calls"], len(replies))
        encoded = [json.dumps(r, ensure_ascii=False, separators=(",", ":")).encode() for r in replies]
        self.assertEqual(counts["response_bytes"], sum(map(len, encoded)))
        self.assertEqual(counts, self.call("stats")["stats"]["total"])

        # The standalone text path writes its rendered reply directly.
        text = subprocess.check_output([BINARY, "find", "--file", "a"],
                                       cwd=self.folder, env=self.env, timeout=15)
        self.assertIn("café".encode(), text)
        after = self.call("stats")["stats"]["total"]
        self.assertEqual(after["response_bytes"] - counts["response_bytes"],
                         len(text.removesuffix(b"\n")))

    def test_repeated_note_counts_a_retry_without_changing_the_reply(self):
        # [field.project] A lost reply can produce two calls for one note.
        note = ("note", "handoff", "Run the parser tests.")
        first = self.call(*note, name="ada")
        self.assertEqual(self.call(*note, name="ada"), first)
        self.call(*note, name="ben")
        stats = self.call("stats", "--storage")["stats"]
        self.assertEqual(stats["storage"]["notes"], 2)
        self.assertEqual(stats["total"]["calls"], 3)
        self.assertEqual(stats["total"].get("replays", 0), 1)

    def test_invalid_input_and_local_counts(self):
        # [field.project] Reports and opted-out calls do not count themselves.
        self.call("work", "private-topic", "private-value", "--file", "../no", "--file", "b",
                  name="private-name", error=True)
        self.call("work", "private-topic", "private-value", "--file", "private-file",
                  name="private-name")
        self.call("status", VAPOR_FIELD_STATS="0")
        self.call("find", "private-query", DO_NOT_TRACK="1")
        self.call("stats", "--days", "31", error=True)
        self.call("stats")
        report = self.call("stats", "--days", "1")["stats"]
        self.assertEqual(report["total"]["calls"], 1)
        self.assertNotIn("private-", json.dumps(report))
        self.assertNotIn("storage", report)
        census = self.call("stats", "--storage")["stats"]["storage"]
        self.assertEqual((census["active"], census["body_bytes"]), (1, len("private-value")))

    def test_standalone_search_counts_only_the_index_it_can_use(self):
        self.call("find", "private-query")
        row, = self.call("stats")["stats"]["rows"]
        self.assertEqual((row["caller"], row.get("chapter_lookups", 0)), ("standalone", 0))
        self.assertEqual((row["operation"], row["misses"]), ("search", 1))

    def test_preview_keeps_each_path_and_evicts_only_from_the_view(self):
        files = ["--file", "a", "--file", "b"]
        self.call("note", "change", "Review b", "--file", "b", name="lead")
        for i in range(6):
            self.call("note", "change", f"Update {i}", "--file", "a", name="lead")
        board = self.call("status", *files)
        self.assertTrue(board["status"]["more_notes"])
        self.assertEqual([e["file"] for e in board["entries"]], ["a"] * 5 + ["b"])
        self.call("note", "change", "Last change", "--file", "a", name="lead")
        delta = self.call("status", *files, "--after", board["status"]["cursor"])
        self.assertEqual(delta["status"]["removed"], [board["entries"][4]["id"]])
        self.assertEqual(len(delta["entries"]), 1)
        self.assertEqual(len(self.call("find", "--file", "a")["entries"]), 7)

    def test_question_beats_later_incidental_mentions(self):
        # [field.project] The subject of a decision counts more than an example.
        best = self.call("decide", "locks", "When should uploads retry? Wait for a lock.",
                         name="lead")["entries"][0]
        for i in range(4):
            self.call("decide", f"metrics.{i}", "Which charts? Plot uploads and retry counts.",
                      name="lead")
        answer = self.call("ask", "When do uploads retry?")
        self.assertEqual(answer["entries"][0]["id"], best["id"])
        self.assertEqual(answer["matches"][0]["id"], best["id"])
        self.assertEqual(answer["matches"][0]["reason"], "title")


if __name__ == "__main__":
    unittest.main()
