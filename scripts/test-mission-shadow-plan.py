#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise the installed CLI's read-only plan on the released v1 session shape."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BINARY = Path(sys.argv[1]).resolve()
record = json.loads((ROOT / "crates/vapor-proto/fixtures/v1.json").read_text())["task_record"]
with tempfile.TemporaryDirectory(prefix="vapor-shadow-plan-") as name:
    home = Path(name)
    identity = home / ".config/vapor/host-id"
    identity.parent.mkdir(parents=True)
    identity.write_text("fixture-host\n")
    path = home / ".local/share/vapor/vapor.db"
    path.parent.mkdir(parents=True)
    db = sqlite3.connect(path)
    db.executescript("""
        CREATE TABLE core_tasks(id TEXT PRIMARY KEY, record_json TEXT NOT NULL,
            facets_json TEXT NOT NULL DEFAULT '{}', field_hlcs_json TEXT NOT NULL DEFAULT '{}',
            hlc TEXT NOT NULL, fence INTEGER NOT NULL DEFAULT 0, changed_cols_json TEXT NOT NULL DEFAULT '[]',
            envelope_json TEXT NOT NULL DEFAULT '{}', updated_at_secs INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE mission_records(id TEXT PRIMARY KEY,host TEXT NOT NULL,project TEXT NOT NULL,
            data TEXT NOT NULL,due INTEGER,affordable_at INTEGER,waiting_question TEXT);
        INSERT INTO mission_records(id,host,project,data) VALUES('known','fixture-host','','{}');
    """)
    for session, host, mission in (("ordinary", "fixture-host", None), ("pass", "fixture-host", "known"),
                                   ("orphan", "fixture-host", "gone"), ("foreign", "another-host", None)):
        facets = {"vapor.mission": {"mission_id": mission}} if mission else {}
        stored = {**record, "id": session, "host_id": host, "facets": facets}
        db.execute("INSERT INTO core_tasks(id,record_json,facets_json,hlc,updated_at_secs) VALUES(?,?,?,'fixture',1)",
                   (session, json.dumps(stored), json.dumps(facets)))
    db.commit()
    db.close()
    expected = {"sessions": 3, "with_stay": 0, "v1_passes": 2, "to_create": 1, "anomalies": ["orphan"]}

    def check_plan():
        before = {p.name: p.read_bytes() for p in path.parent.iterdir()}
        result = subprocess.run([str(BINARY), "mission", "migrate", "--plan", "--implicit"],
                                env={**os.environ, "HOME": str(home)}, capture_output=True, check=True, text=True)
        assert json.loads(result.stdout) == expected, result.stdout
        assert {p.name: p.read_bytes() for p in path.parent.iterdir()} == before

    check_plan()
    with sqlite3.connect(path) as writer:
        assert writer.execute("PRAGMA journal_mode=WAL").fetchone() == ("wal",)
        writer.execute("UPDATE core_tasks SET updated_at_secs=2 WHERE id='ordinary'")
        writer.commit()
        check_plan()
    writer.close()
    check_plan()
print("The installed CLI reproduced the v1 plan without modifying the database or its rollback/WAL sidecars.")
