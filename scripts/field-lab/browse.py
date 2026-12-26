#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Save a private, searchable HTML copy of this project's Field records."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from lab import offline


def read(binary, page):
    return subprocess.check_output([binary, "--history", "--json", "--page", str(page)],
                                   timeout=15, stderr=subprocess.DEVNULL)


def history(binary):
    # With --history, the standalone command returns newest IDs first.
    rows = []
    number = 1
    while True:
        result = json.loads(read(binary, number))
        entries = result["entries"]
        if result["chapters"] or not isinstance(entries, list) or type(result["more"]) is not bool:
            raise ValueError("Unexpected Field data. Check the standalone command.")
        for row in entries:
            if type(row["id"]) is not int or row["id"] <= 0 or (rows and row["id"] >= rows[-1]["id"]):
                raise ValueError("Field record order changed. Try again when writers finish.")
            rows.append(row)
        if not result["more"]:
            return rows
        if not entries:
            raise ValueError("Field returned an incomplete page. Retry the export.")
        number += 1


def snapshot(binary):
    # [field.project] A replacement shifts page offsets. Finishing work only
    # changes an older row, so comparing the first page alone would miss it.
    rows = history(binary)
    at = int(time.time())
    if rows != history(binary):
        raise ValueError("Field changed during the export. Try again when writers finish.")
    # Match the board's time floor after a backward clock change.
    for row in rows:
        at = max(at, row["at"], row["ended"] or 0)
    ids = {row["id"]: str(i) for i, row in enumerate(rows, 1)}
    sessions = {}
    entries = []
    for row in rows:
        if row["kind"] == "work" and (row["ended"] is not None or row["expires"] <= at):
            continue
        if row["kind"] not in ("work", "note", "decision"):
            raise ValueError("Unknown record type. Check the standalone command.")
        author = row["session"] or "Local terminal"
        if row["session"] and not author.startswith("local:"):
            author = sessions.setdefault(author, f"Session {len(sessions) + 1}")
        entry = {k: row[k] for k in ("at", "kind", "topic", "text", "file", "source", "ended", "expires")}
        entries.append(dict(entry, id=ids[row["id"]], author=author,
                            replaces=ids[row["replaces"]] if row["replaces"] is not None else None))
    return dict(project="Project board", workspace="Private copy", board="local", as_of=at,
                entries=entries)


def export(binary, output):
    if "VAPOR_SESSION_ID" in os.environ:
        raise ValueError("Run the export in a terminal outside a Vapor session.")
    if output.suffix.lower() != ".html":
        raise ValueError("Choose a new file ending in .html.")
    html = offline(snapshot(binary)).replace("Local preview · Sample project", "Offline · Text search", 1)
    html = html.replace("<head>", (
        '<head><meta http-equiv="Content-Security-Policy" content="'
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; base-uri 'none'"
        '">'
    ), 1)
    # Linking the finished private file fails if the destination already exists.
    with tempfile.NamedTemporaryFile(dir=output.parent, mode="w", encoding="utf-8") as temp:
        temp.write(html)
        temp.flush()
        os.fsync(temp.fileno())
        os.link(temp.name, output)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="The copy includes notes, active work, decision history, and sources. Keep it private.",
    )
    parser.add_argument("--binary", required=True, type=Path, help="Path to the standalone vapor-field")
    parser.add_argument("--output", required=True, type=Path, help="New .html file in a private folder")
    args = parser.parse_args()
    try:
        export(args.binary.resolve(strict=True), args.output)
    except FileExistsError:
        parser.error("The output file exists. Choose a different name.")
    except subprocess.SubprocessError:
        parser.error("Field could not read the board. Run vapor-field --history to check the project.")
    except (AttributeError, KeyError, TypeError, json.JSONDecodeError):
        parser.error("Unexpected Field data. Check the standalone command.")
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(f"Open {args.output} in your browser. This private copy includes decision history and sources.")


if __name__ == "__main__":
    main()
