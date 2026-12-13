#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Plan or reconcile native human prompts in the owner's private history. Output is counts only."""

import argparse
import collections
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import stat
import subprocess
import tempfile
import time


# Match the CLI stdin limit, HTTP body limit, and per-prompt UTF-8 limit.
MAX_HISTORY_BODY = 5 * 1024 * 1024
MAX_HISTORY_TEXT = 64 * 1024


def encode(body):
    return json.dumps(body, ensure_ascii=False).encode("utf-8")


def run(argv, body=None):
    return run_bytes(argv, b"" if body is None else encode(body))


def run_bytes(argv, data):
    result = subprocess.run(
        argv, input=data, capture_output=True, timeout=180, check=False
    )
    if result.returncode:
        raise RuntimeError("A local history command failed")
    return json.loads(result.stdout)


def send_history(vapor, packet, *, apply):
    # Check identity conflicts and size before any write. The host validates
    # and commits each request separately.
    seen = set()
    for change in packet["changes"]:
        if change["exchange_id"] in seen:
            raise RuntimeError("Duplicate history exchange")
        seen.add(change["exchange_id"])
        if change["action"] == "upsert" and len(change["text"].encode("utf-8")) > MAX_HISTORY_TEXT:
            raise RuntimeError("History text is too large")

    def parts(rows):
        # Escaping can push valid prompts past the wire limit. Send exactly
        # the measured bytes, with the same session and project in every part.
        data = encode(dict(packet, changes=rows))
        if len(data) <= MAX_HISTORY_BODY and len(rows) <= 64:
            return [data]
        if len(rows) < 2:
            raise RuntimeError("History request is too large")
        mid = len(rows) // 2
        return parts(rows[:mid]) + parts(rows[mid:])

    argv = [vapor, "history", "apply" if apply else "plan", "--batch-stdin"]
    changed = 0
    for body in parts(packet["changes"]):
        result = run_bytes(argv, body)
        count = result.get("changed") if isinstance(result, dict) else None
        if type(count) is not int or count < 0:
            raise RuntimeError("Invalid history result")
        changed += count
    return changed


def readonly(path):
    return sqlite3.connect(path.resolve(strict=True).as_uri() + "?mode=ro", uri=True)


def native_paths(source_keys):
    """Stat only default native roots. The Trail binary independently checks each supplied path."""
    home = Path.home()
    roots = [
        ("codex", home / ".codex/sessions"),
        ("codex", home / ".codex/archived_sessions"),
        ("claude", home / ".claude/projects"),
        ("antigravity", home / ".gemini/antigravity-cli/brain"),
    ]
    for harness, folders in [
        ("claude", ["config/projects"]),
        ("codex", ["home/sessions", "home/archived_sessions"]),
    ]:
        for family in ("profiles", "personal"):
            root = home / ".local/state/diocles" / f"{harness}-{family}"
            if root.is_dir():
                for p in root.iterdir():
                    if (
                        not p.is_symlink()
                        and len(p.name) == 64
                        and all(c in "0123456789abcdef" for c in p.name)
                    ):
                        roots.extend((harness, p / folder) for folder in folders)
    paths = {}
    for harness, root in roots:
        if not root.is_dir() or root.is_symlink():
            continue
        for folder, dirs, files in os.walk(root):
            dirs[:] = [
                d
                for d in dirs
                if d not in ("tool-results", "file-history", "debug", "memory")
                and not (Path(folder) / d).is_symlink()
            ]
            for name in files:
                if name.endswith(".jsonl"):
                    path = Path(folder) / name
                    k = hashlib.sha256(f"{harness}:{path}".encode()).hexdigest()[:24]
                    if k in source_keys and not path.is_symlink():
                        paths[k] = str(path)
    return paths


def metadata_snapshot(live, copied):
    # Never read source state, transcript paths, tool rows, prompts, or assistant text.
    live.execute("BEGIN")
    for table, cols, where in [
        (
            "sources",
            "src,harness,sid,kind,size,cursor,active,skipped,project,dev,inode,mtime",
            "active=1",
        ),
        (
            "exchanges",
            "src,id,native_turn,started,ended,status,words,blocked",
            "src IN (SELECT src FROM sources WHERE active=1)",
        ),
    ]:
        params = ",".join("?" for _ in cols.split(","))
        copied.executemany(
            f"INSERT INTO {table}({cols}) VALUES({params})",
            live.execute(f"SELECT {cols} FROM {table} WHERE {where}"),
        )
    copied.commit()
    live.rollback()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--trail", required=True, type=Path)
    p.add_argument("--vapor", required=True, type=Path)
    p.add_argument("--trail-sha256", required=True)
    p.add_argument("--after", required=True, type=int, help="inclusive Unix timestamp")
    p.add_argument(
        "--before",
        type=int,
        help="exclusive Unix timestamp; defaults to start of this run",
    )
    mode = p.add_mutually_exclusive_group()
    mode.add_argument("--apply", action="store_true")
    mode.add_argument(
        "--source-counts-only",
        action="store_true",
        help="Count Trail replay outcomes in memory without opening the host history API",
    )

    p.add_argument(
        "--refresh-changed-sources",
        action="store_true",
        help="Rebuild changed sources once in the private metadata snapshot and retry unavailable exchanges",
    )
    p.add_argument(
        "--trail-db",
        type=Path,
        default=Path.home() / ".local/share/vapor-trail/trail.sqlite3",
    )
    args = p.parse_args()
    with args.trail.open("rb") as binary:
        sha = hashlib.sha256()
        for block in iter(lambda: binary.read(256 * 1024), b""):
            sha.update(block)
    if sha.hexdigest() != args.trail_sha256:
        p.error("Trail binary checksum mismatch")
    before = args.before if args.before is not None else int(time.time())
    if not 0 <= args.after < before:
        p.error("Invalid time interval")
    if (
        subprocess.check_output([args.trail, "--version"]).strip()
        != b"vapor-trail 0.6.7"
    ):
        p.error("Trail 0.6.7 is required")
    if not args.source_counts_only:
        # Verify this exact host can authenticate the caller before replaying source
        # text. An empty plan is in-memory and cannot create a retained index.
        try:
            empty = dict(session_id="codex:" + "0" * 24, project=None, changes=[])
            if send_history(args.vapor, empty, apply=False) != 0:
                raise RuntimeError("Invalid empty history plan")
        except (RuntimeError, OSError, subprocess.SubprocessError):
            p.exit(1, "The running local daemon could not authorize History. Check its version and use the owner's local client.\n")
    targets = collections.defaultdict(set)
    with tempfile.TemporaryDirectory(prefix="vapor-history-metadata-") as scratch:
        snapshot = Path(scratch) / "trail.sqlite3"
        run([args.trail, "--db", snapshot, "list", "--limit", "1"])
        source_keys = {}
        with readonly(args.trail_db) as live, sqlite3.connect(snapshot) as copied:
            try:
                if live.execute("PRAGMA application_id").fetchone() != (0x54524C31,):
                    p.error("Unrecognized Trail index")
            except sqlite3.OperationalError:
                # Some SQLite builds cannot open a WAL database without
                # sidecars in read-only mode. Check the empty private index.
                try:
                    with readonly(snapshot) as probe:
                        probe.execute("PRAGMA application_id").fetchone()
                except sqlite3.OperationalError:
                    p.exit(1, "Python could not read a temporary Trail index in read-only mode. "
                           "Put Python 3.9 or later with read-only SQLite WAL support first on PATH and retry.\n")
                raise
            metadata_snapshot(live, copied)
            for sid, src, id_ in copied.execute(
                """SELECT s.sid,s.src,e.id FROM exchanges e JOIN sources s ON s.src=e.src
                 WHERE s.kind='parent' AND s.active=1 AND (e.words>0 OR e.blocked!=0) AND e.started>=? AND e.started<?""",
                (args.after, before),
            ):
                targets[sid].add(id_)
                source_keys[sid] = src
        if not args.source_counts_only:
            # Reconcile every previously retained reference, including disappeared
            # sources. Only the authenticated local daemon reads its retained index.
            query = dict(q="", limit=50, after=args.after, before=before)
            while True:
                prior = run([args.vapor, "history", "prompts", "--query-stdin"], query)
                for item in prior["items"]:
                    doc = item["id"]
                    targets[item["session_id"]].add(
                        doc.rsplit("/", 1)[-1].split("@", 1)[0]
                    )
                if not prior["next_cursor"]:
                    break
                query["cursor"] = prior["next_cursor"]
        paths = native_paths(set(source_keys.values()))
        batches = [
            (sid, ids[i : i + 64])
            for sid, group in sorted(targets.items())
            for ids in [sorted(group)]
            for i in range(0, len(ids), 64)
        ]
        aggregate = collections.Counter(
            sessions=len(targets),
            batches=len(batches),
            located_sources=len(paths),
            after=args.after,
            before=before,
        )

        def page(batch):
            sid, ids = batch
            req = {"session_id": sid, "exchange_ids": ids}
            if source_keys.get(sid) in paths:
                req["source"] = paths[source_keys[sid]]
            rows = run([args.trail, "--db", snapshot, "history-documents"], req)
            if (
                rows["version"] != 1
                or rows["session_id"] != sid
                or rows["source_kind"] != "human_prompt"
                or [r["exchange_id"] for r in rows["documents"]] != ids
            ):
                raise RuntimeError("Inconsistent Trail result")
            changes = []
            retry_ids = []
            counts = collections.Counter()
            for doc in rows["documents"]:
                id_ = doc["exchange_id"]
                action = doc["action"]
                counts[action] += 1
                if action == "upsert":
                    if not args.after <= doc["started"] < before:
                        raise RuntimeError("Trail time is outside the requested window")
                    changes.append(
                        {
                            "action": "upsert",
                            "kind": "prompt",
                            "exchange_id": id_,
                            "started_at_secs": int(doc["started"]),
                            "text": doc["human_prompt"],
                        }
                    )
                elif action == "suppress":
                    changes.append({"action": "suppress", "exchange_id": id_})
                elif action != "unavailable":
                    raise RuntimeError("Unexpected Trail action")
                if action != "upsert":
                    counts[f"reason_{doc['reason']}"] += 1
                if action == "unavailable" and doc["reason"] == "index_changed":
                    retry_ids.append(id_)
            project = rows["project"]
            if project and not re.fullmatch(r"[A-Za-z0-9._-]{1,80}", project):
                project = None
            return (
                dict(session_id=sid, project=project, changes=changes),
                counts,
                retry_ids,
            )

        def admit(packet, counts, *, retry=False):
            if packet["changes"] and not args.source_counts_only:
                changed = send_history(args.vapor, packet, apply=args.apply)
                aggregate["changed" if args.apply else "admissible"] += changed
            if retry:
                aggregate["retried"] += sum(
                    counts[k] for k in ("upsert", "suppress", "unavailable")
                )
                for action in ("upsert", "suppress", "unavailable"):
                    aggregate["retry_" + action] += counts[action]
                aggregate["unavailable"] -= sum(
                    counts[k] for k in ("upsert", "suppress")
                )
                aggregate["reason_index_changed"] -= sum(
                    counts[k] for k in ("upsert", "suppress", "unavailable")
                )
                counts["unavailable"] = 0
            aggregate.update(counts)

        retry = collections.defaultdict(list)
        projects = {}
        with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
            # Keep at most three pages of unsaved text in memory.
            for i in range(0, len(batches), 3):
                for packet, counts, retry_ids in pool.map(page, batches[i : i + 3]):
                    admit(packet, counts)
                    if retry_ids:
                        sid = packet["session_id"]
                        retry[sid].append(retry_ids)
                        projects[sid] = packet["project"]
        if args.refresh_changed_sources:
            aggregate["initial_unavailable"] = aggregate["unavailable"]
            for sid, pages in retry.items():
                source = paths.get(source_keys.get(sid))
                if not source:
                    continue
                try:
                    info = Path(source).lstat()
                except OSError:
                    continue
                if not stat.S_ISREG(info.st_mode) or info.st_size > 128 * 1024 * 1024:
                    continue
                harness = {"antigravity": "agy", "codex": "codex", "claude": "claude"}[
                    sid.split(":", 1)[0]
                ]
                argv = [
                    args.trail,
                    "--db",
                    snapshot,
                    "sync",
                    "--rebuild",
                    "--" + harness,
                    source,
                ]
                if projects[sid]:
                    argv.extend(["--project", projects[sid]])
                # Source retention stays off. The real ledger is never passed to sync.
                # The later verified replay still rejects replacement or concurrent appends.
                run(argv)
                for ids in pages:
                    packet, counts, _ = page((sid, ids))
                    admit(packet, counts, retry=True)
    print(
        json.dumps(
            {
                "mode": "applied"
                if args.apply
                else "source_counts"
                if args.source_counts_only
                else "dry_run",
                **aggregate,
            },
            sort_keys=True,
        )
    )


if __name__ == "__main__":
    try:
        main()
    except (
        OSError,
        ValueError,
        RuntimeError,
        subprocess.SubprocessError,
        sqlite3.Error,
    ) as e:
        # Error strings from commands or rows may contain source text. Emit only the category.
        raise SystemExit(
            "History import stopped. Repeat the same window to resume ("
            + type(e).__name__
            + ")."
        )
