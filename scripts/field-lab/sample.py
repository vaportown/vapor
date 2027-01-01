# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""A private, disposable Field project. Only synthetic authored records leave its database."""

import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
import uuid

HERE = Path(__file__).resolve().parent
HARBOR = HERE / "eval" / "harbor.json"


class Sample:
    def __init__(self, base, binary):
        self.binary = binary.resolve(strict=True)
        self.root = Path(tempfile.mkdtemp(dir=base, prefix="harbor-")).resolve()
        self.project = self.root / "project"
        # Match Vapor’s nearest Git directory, even if TMPDIR is inside a checkout.
        (self.project / ".git").mkdir(parents=True)
        self.database = self.root / ".local/share/vapor/vapor.db"
        self.show_checks = False
        self.workspace = uuid.uuid4().hex

    def run(self, *args, folder=None):
        # Keep the CLI out of the developer's session, settings, and database.
        proc = subprocess.run([self.binary, *args, "--json"], env={"HOME": str(self.root),
                              "PATH": "/usr/bin:/bin"}, cwd=folder or self.project,
                              capture_output=True, text=True, timeout=10)
        if proc.returncode:
            raise RuntimeError(proc.stderr.strip())
        return json.loads(proc.stdout)

    def seed(self, records):
        numbers = {}
        for i, row in enumerate(records, 1):
            verb = "decide" if row["kind"] == "decision" else row["kind"]
            args = ["--as", row["author"], verb, row["topic"], row["text"]]
            for key in ("file", "source"):
                if key in row:
                    args.extend(["--" + key, row[key]])
            if "replaces" in row:
                args.extend(["--replaces", str(numbers[row["replaces"]])])
            numbers[i] = self.run(*args)["entries"][0]["id"]

    def export(self):
        # A single read transaction covers the board, its previous decisions and all
        # pages. Numbers, absolute paths and the database itself stay on the host.
        db = sqlite3.connect(self.database.as_uri() + "?mode=ro", uri=True)
        try:
            db.execute("BEGIN")
            at = int(time.time())
            key = "git:" + str(self.project / ".git")
            record = db.execute("SELECT board FROM field_boards WHERE project=?", (key,)).fetchone()
            if record is None:
                raise sqlite3.DatabaseError("Harbor has no records.")
            board = record[0]
            (revision,) = db.execute("""
                SELECT count(*) FROM field_changes c JOIN field_entries e ON e.id=c.entry
                WHERE e.project=?
            """, (key,)).fetchone()
            if db.execute("SELECT 1 FROM sqlite_master WHERE name='field_renewals'").fetchone():
                count, latest = db.execute("""
                    SELECT count(*), max(at) FROM field_renewals WHERE project=?
                """, (key,)).fetchone()
                revision += count
                at = max(at, latest or 0)
            db.row_factory = sqlite3.Row
            rows = db.execute("""
                SELECT change.event AS id, e.kind, e.topic, e.body AS text, e.file,
                       e.session AS author, e.at, e.expires, e.ended,
                       old.event AS replaces, e.source
                FROM field_entries AS e
                JOIN field_changes AS change ON change.entry=e.id AND change.op='write'
                LEFT JOIN field_changes AS old ON old.entry=e.replaces AND old.op='write'
                WHERE e.project=? ORDER BY change.seq DESC
            """, (key,))
            entries = [dict(row) for row in rows]
            at = max([at] + [r["ended"] or r["at"] for r in entries])
        finally:
            db.close()
        checks = []
        if self.show_checks:
            for item in self.run("checks", "upload.retry", "--history")["checks"]:
                # Leave local row numbers, paths and writer identities in the temporary home.
                checks.append(dict(topic=item["check"]["id"], state=item["state"],
                                   claim=item["check"]["claim"], control=item["check"]["control"],
                                   counterexample=item["check"]["counterexample"],
                                   attempts=[dict(revision=a["revision"], outcome=a["outcome"],
                                                  failure=a["failed_case"]) for a in item["attempts"]]))
        return dict(checks=checks, workspace="Personal", workspace_id=self.workspace, project="Harbor",
                    board=board, revision=revision, as_of=at, entries=entries)


def write_snapshot(path, data):
    # A disconnect must leave the reader with either complete snapshot.
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False) as handle:
        staging = Path(handle.name)
        try:
            json.dump(data, handle, ensure_ascii=False, allow_nan=False)
            handle.flush()
            os.fsync(handle.fileno())
            os.replace(staging, path)
        finally:
            staging.unlink(missing_ok=True)
