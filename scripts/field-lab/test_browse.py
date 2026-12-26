# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Exercise the private browser export without opening a person's board."""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from browse import export


def record(number, **changes):
    return dict(dict(id=number, at=40, kind="decision", topic="retry", text="Wait.",
                     file="upload.rs", source=None, session=None, expires=None, ended=None,
                     replaces=None), **changes)


def page(*rows, more=False):
    return json.dumps(dict(entries=rows, chapters=[], more=more)).encode()


class Browse(unittest.TestCase):
    def setUp(self):
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        self.output = Path(home.name) / "board.html"
        self.binary = Path(home.name) / "vapor-field"
        env = patch.dict(os.environ, {"HOME": home.name}, clear=True)
        env.start()
        self.addCleanup(env.stop)

    # [field.project]
    def test_offline_copy_preserves_decisions_and_omits_ended_work(self):
        note = '</script><img src="https://example.org/">'
        pages = [
            page(record(81, kind="note", text=note, session="session-identifier"),
                 record(80, replaces=22, session="local:lucy", source="https://example.org/"),
                 more=True),
            page(record(23, kind="work", expires=41), record(22, ended=40)),
        ]
        with patch("browse.read", side_effect=pages * 2) as run:
            export(self.binary, self.output)
        self.assertEqual([call.args[1] for call in run.call_args_list], [1, 2, 1, 2])
        self.assertEqual(self.output.stat().st_mode & 0o777, 0o600)
        html = self.output.read_text()
        for absent in (note, "session-identifier", 'src="app.js"', 'href="style.css"'):
            self.assertNotIn(absent, html)
        self.assertIn("default-src 'none'", html)
        payload = html.split("window.FIELD_SNAPSHOT = ", 1)[1]
        data = json.JSONDecoder().raw_decode(payload)[0]
        found, current, old = data["entries"]
        self.assertEqual(found["text"], note)
        self.assertEqual(current["replaces"], old["id"])
        self.assertEqual(current["source"], "https://example.org/")
        self.assertEqual(current["author"], "local:lucy")
        self.assertTrue(old["ended"])

    def test_only_the_standalone_history_command_runs_outside_a_session(self):
        self.binary.write_text(
            "#!/bin/sh\n"
            'test "$*" = "--history --json --page 1" || exit 1\n'
            f"echo '{page().decode()}'\n"
        )
        self.binary.chmod(0o700)
        with patch.dict(os.environ, {"VAPOR_SESSION_ID": "unit"}), self.assertRaises(ValueError):
            export(self.binary, self.output)
        self.assertFalse(self.output.exists())
        export(self.binary, self.output)
        self.assertTrue(self.output.is_file())

    def test_rejects_a_moving_board_and_incomplete_history(self):
        for responses in ([page(record(2)), page(record(2, ended=41))],
                          [page(record(2), more=True), page(record(2))],
                          [page(record(2, kind="chapter"))] * 2,
                          [page(more=True)], [b"{"]):
            with self.subTest(responses=responses), patch("browse.read", side_effect=responses):
                with self.assertRaises(ValueError):
                    export(self.binary, self.output)
                self.assertFalse(self.output.exists())

    def test_never_publishes_partial_data_or_replaces_another_file(self):
        with patch("browse.read", return_value=page()):
            with patch("os.link", side_effect=InterruptedError), self.assertRaises(InterruptedError):
                export(self.binary, self.output)
            self.assertEqual(list(self.output.parent.iterdir()), [])
            self.output.write_text("Keep this file.")
            with self.assertRaises(FileExistsError):
                export(self.binary, self.output)
            self.assertEqual(self.output.read_text(), "Keep this file.")


if __name__ == "__main__":
    unittest.main()
