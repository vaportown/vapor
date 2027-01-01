#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Replay one offline handoff against the standalone executable and Vapor.

Build with cargo build --locked --bin vapor-field --bin vapor --bin vapord.
This is an opt-in end-to-end measurement. It uses a temporary home, project,
worktree, and private daemon. It never runs a model or reads personal data.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import math
import os
from pathlib import Path
import random
import sqlite3
import statistics
import subprocess
import tempfile
from threading import Barrier
import time


def check(condition, why):
    if not condition:
        raise RuntimeError(why)


@contextmanager
def daemon(bins, home, env, read):
    sock = home / "d.sock"
    state = home / ".config/vapor/pool.json"
    service = subprocess.Popen(
        [bins / "vapord", "--socket", sock, "--state", state],
        cwd=home, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        deadline = time.monotonic() + 30
        while service.poll() is None and time.monotonic() < deadline:
            if sock.exists() and read().returncode == 0:
                break
            time.sleep(0.05)
        else:
            raise RuntimeError("The fixture daemon did not start")
        yield
    finally:
        # Request shutdown of only the service started by this fixture.
        service.terminate()
        service.wait(timeout=15)


def summary(samples):
    return {"p50_ms": round(statistics.median(samples), 2),
            "p95_ms": round(sorted(samples)[math.ceil(len(samples) * .95) - 1], 2)}


def measure(read, trials, expected):
    samples = []
    for _ in range(trials):
        start = time.perf_counter_ns()
        result = read()
        samples.append((time.perf_counter_ns() - start) / 1e6)
        check(result == expected, "A timed lookup changed the answer")
    return summary(samples)


def contend(read, file, decision, page, workers, trials):
    """Compare a file lookup alone with the same lookup during broad searches."""
    cases = {
        "file": ([*file, "--kind", "decision"], [decision]),
        "miss": (["find", "unmentioned-374923"], []),
        "board": ([], page),
        "ask": (["ask", "Which lock before retrying?"], [decision]),
    }
    start = Barrier(workers)

    def query(label):
        args, expected = cases[label]
        start.wait(timeout=30)
        before = time.perf_counter_ns()
        actual = read(*args, client="field")
        elapsed = (time.perf_counter_ns() - before) / 1e6
        check(actual == expected, f"Concurrent {label} lookup changed the answer")
        return label, elapsed

    rng = random.Random(92)
    bursts = {"files": ["file"] * workers, "mixed": list(cases) * (workers // 4)}
    samples = {name: {k: [] for k in labels} for name, labels in bursts.items()}
    with ThreadPoolExecutor(workers) as pool:
        for trial in range(trials + 1):
            for name in rng.sample(list(bursts), 2):
                for label, elapsed in pool.map(query, rng.sample(bursts[name], workers)):
                    if trial:  # Warm up both distributions once.
                        samples[name][label].append(elapsed)
    return {name: {k: dict(n=len(v), **summary(v)) for k, v in results.items()}
            for name, results in samples.items()}


def cold_start(bins, rounds):
    # Two fresh connections can both try to switch the new file to WAL.
    # Losing writers must see the winner, without an opaque SQLite busy error.
    def compete(name):
        return subprocess.run(
            [bins / "vapor-field", "--as", name, "work", "upload", "Check.",
             "--file", "src/upload.rs", "--json"],
            cwd=folder, env=dict(HOME=folder, PATH=os.defpath),
            capture_output=True, text=True, timeout=30,
        )

    with ThreadPoolExecutor(4) as workers:
        for _ in range(rounds):
            with tempfile.TemporaryDirectory(prefix="vf-cold-") as folder:
                attempts = list(workers.map(compete, ["ada", "ben", "cam", "dan"]))
                losers = [a.stderr for a in attempts if a.returncode]
                wins = [a for a in attempts if not a.returncode]
                check(len(wins) == 1, f"Expected one initial reservation: {losers}")
                number = json.loads(wins[0].stdout)["entries"][0]["id"]
                check(len(losers) == 3 and all(f"Reservation #{number} is active." in error for error in losers),
                      f"First write did not yield one owner and three conflicts: {losers}")


def exercise(home, bins, rows, trials, past_work=0, workers=0, local_counts=False):
    env = dict(HOME=str(home), PATH=os.defpath, GIT_CONFIG_NOSYSTEM="1",
               VAPOR_TELEMETRY_DISABLED="1", VAPOR_DISABLE_UPDATES="1")
    if not local_counts:
        env["DO_NOT_TRACK"] = "1"
    service_env = dict(env, VAPOR_DAEMON_URL=f"unix://{home}/d.sock")
    (home / ".config/vapor").mkdir(parents=True, mode=0o700)
    repo, peer, other = home / "demo", home / "peer", home / "other/demo"
    for folder in [repo, other]:
        folder.mkdir(parents=True)
        git = ["git", "-c", "user.name=Example", "-c", "user.email=user@example.org"]
        subprocess.run([*git, "init", "-q"], cwd=folder, env=env, check=True)
        subprocess.run([*git, "commit", "--allow-empty", "-q", "-m", "Start"],
                       cwd=folder, env=env, check=True)
    subprocess.run(["git", "worktree", "add", "-q", str(peer)], cwd=repo, env=env, check=True)

    def call(*args, cwd=repo, client="vapor-field"):
        standalone = client == "vapor-field"
        command = [bins / client] if standalone else [bins / "vapor", client]
        return subprocess.run([*command, *map(str, args), "--json"], cwd=cwd,
                              env=env if standalone else service_env, text=True,
                              capture_output=True, timeout=30)

    def read(*args, **kwargs):
        result = call(*args, **kwargs)
        check(result.returncode == 0, result.stderr)
        return json.loads(result.stdout)["entries"]

    target = "src/upload.rs"
    topic = "upload.retry"
    file = ["--file", target]
    source = ["--source", "https://example.org/locks#retry"]
    ada = ["--as", "ada"]
    ben = ["--as", "ben"]
    same = [*ada, "note", "upload.test", "Exercise the delay.", *source, "--file", "tests/upload.rs"]
    original = read(*same)[0]
    db = home / ".local/share/vapor/vapor.db"
    # Seed a dated decision and unrelated notes on the same board, without
    # changing the system clock or waiting for the next UTC day.
    with sqlite3.connect(db) as conn:
        project, = conn.execute("SELECT project FROM field_entries").fetchone()
        if past_work:
            # Completed reservations have a done event. One in nine expired
            # without a release. No file overlaps its previous reservation.
            def reservations():
                for i in range(past_work):
                    at = 1767225600 - 7200 - (past_work - i) * 8
                    yield (project, at, f"src/job{i % 600}.rs", at + 3600,
                           at + 2700 if i % 9 else None)
            conn.executemany(
                "INSERT INTO field_entries(project,session,at,kind,topic,file,body,expires,ended) "
                "VALUES(?,'local:ben',?,'work','tests',?,'Review tests.',?,?)", reservations())
            conn.execute("INSERT INTO field_changes(entry,op,author,at) "
                         "SELECT id,'done',session,ended FROM field_entries "
                         "WHERE kind='work' AND ended IS NOT NULL")
        insert = ("INSERT INTO field_entries(project,session,at,kind,topic,file,body) "
                  "VALUES(?,'local:ada',1767225600,?,?,?,?)")
        old = conn.execute(insert, (project, "decision", topic, target,
                                   "Try again immediately.")).lastrowid
        conn.executemany(insert, ((project, "note", f"upload.{n}", f"lib/{n}/upload.rs",
                                  "Wait for the lock.") for n in range(rows)))
    conn.close()
    # Measure the on-disk file with no open connections keeping a WAL alive.
    report = {"distractors": rows, "trials": trials, "seed_bytes": db.stat().st_size,
              "workers": workers, "past_work": past_work, "local_counts": local_counts}
    with daemon(bins, home, service_env, lambda: call(client="field")):
        choice = read("decide", topic, "Wait for the lock before retrying.",
                      "--replaces", old, *source, client="field")[0]
        check(choice["file"] == target, "Replacement lost the file")
        check(call(*ben, "decide", topic, "Undo.", "--replaces", choice["id"]).returncode,
              "Local writer replaced a terminal decision")
        read(*ada, "note", topic, "Old run said try again immediately.", *file)
        check(read(*same, cwd=peer) == [original], "A lost reply duplicated the note")
        check(read(*source, cwd=other) == [], "Other project leaked into results")
        check(len(read(*source)) == 2, "One source must lead to both uses")
        check(not read("find", "immediately", "--kind", "decision", *file),
              "A stale mention was promoted to a decision")
        check(not read("find", "--file", "upload.rs"), "Basename gave a false positive")
        check(call(*ben, "note", topic, "Bad path", "--file", "../src/upload.rs").returncode,
              "Traversal was accepted")
        before = read(*file, "--until", "2026-01-02", client="board")
        check([entry["id"] for entry in before] == [old] and before[0]["ended"] is None,
              "Snapshot leaked a later change")
        check(not read(*file, "--until", "2026-01-01"), "End time was inclusive")
        records = read(*file, "--history")
        check([e["kind"] for e in records] == ["note", "decision", "decision"],
              "Incomplete history")
        # Count the candidate lines a literal path search has to disambiguate.
        # Give both methods the same three authored records and metadata.
        (repo / "history.jsonl").write_text("".join(json.dumps(e) + "\n" for e in records))
        grep = subprocess.run(["git", "grep", "--no-index", "-F", target, "--", "history.jsonl"],
                              cwd=repo, env=env, check=True, capture_output=True, text=True)
        report["literal_path_candidates"] = len(grep.stdout.splitlines())
        check(report["literal_path_candidates"] == 3, "The baseline lost a record")
        for client in ("vapor-field", "field"):
            def lookup():
                return read("find", *file, "--kind", "decision", client=client, cwd=peer)
            def question():
                return read("ask", "Which lock before retrying?", *file, client=client, cwd=peer)
            check(not read("ask", "Try again immediately", client=client, cwd=peer),
                  "A replaced decision or a note became the answer")
            check(not read("ask", "Which lock before retrying?", client=client, cwd=other),
                  "Question crossed project boundaries")
            def board():
                return read(client=client, cwd=peer)
            page = board()
            check(page[0] == choice and len(page) == min(25, rows + 3),
                  "Opening the board lost the decision or the first page")
            report[client] = {
                "question": measure(question, trials, [choice]),
                "current_decision": measure(lookup, trials, [choice]),
                "first_page": measure(board, trials, page),
            }

        if workers:
            report["concurrent"] = contend(read, file, choice, page, workers, trials)
        if local_counts:
            metrics = json.loads(call("stats", "--storage", client="field").stdout)["stats"]
            census = metrics["storage"]
            check(metrics["recording"] and metrics["total"]["calls"] > 0,
                  "No local activity counts")
            check(census["expired"] + census["finished"] == past_work, "History count changed")
        with ThreadPoolExecutor(2) as pool:
            one = pool.submit(call, *ada, "work", topic, "Fix retry.", *file)
            two = pool.submit(call, "work", "upload.test", "Add coverage.", *file,
                              cwd=peer, client="board")
            attempts = [one.result(), two.result()]
        wins = [a for a in attempts if a.returncode == 0]
        check(len(wins) == 1, "Expected one owner")
        job = json.loads(wins[0].stdout)["entries"][0]
        check(any(a.returncode and f"Reservation #{job['id']} is active." in a.stderr for a in attempts),
              "Expected the other writer to see the reservation number")
        if local_counts:
            # [field.project] The daemon can buffer the final partial batch.
            # Stop with no new receipt to prompt another flush.
            for _ in range(7):
                read("status", *file, client="field")
            recorded = json.loads(call("stats", client="field").stdout)["stats"]["total"]
    if local_counts:
        saved = json.loads(call("stats").stdout)["stats"]["total"]
        check(saved.get("calls") == recorded["calls"],
              f"Shutdown kept {saved.get('calls', 0)} of {recorded['calls']} calls")
    with daemon(bins, home, service_env, lambda: call(client="board")):
        check(read(*file, client="field")[:2] == [job, choice], "Restart lost state")
        check(read("ask", "Which lock before retrying?", client="field") == [choice],
              "The decision or its source changed across restart")
        check(call(*ben, "done", job["id"]).returncode, "Wrong writer finished work")
        read("done", job["id"], client="field")
        check(not read("--kind", "work"), "Finished work appears active")
        check(read(*same) == [original], "Restart lost retry identity")
        check(call("decide", topic, "Undo.", "--replaces", old, client="field").returncode,
              "Stale replacement succeeded")
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", default="target/debug", type=Path)
    parser.add_argument("--rows", type=int, default=10000)
    parser.add_argument("--trials", type=int, default=30)
    parser.add_argument("--cold-races", type=int, default=10)
    parser.add_argument("--past-work", type=int, default=0, help="Released or expired reservations")
    parser.add_argument("--workers", type=int, default=0, help="Concurrent reads per burst (4 to 64)")
    parser.add_argument("--local-counts", action="store_true", help="Measure with Field counts on")
    opts = parser.parse_args()
    if opts.workers not in range(0, 65, 4):
        parser.error("Use a multiple of four workers up to 64, or zero to skip bursts")
    if opts.rows < 0 or opts.past_work < 0 or opts.trials < 1 or opts.cold_races < 0:
        parser.error("Use at least one trial and a nonnegative row count")
    cold_start(opts.bin_dir.resolve(), opts.cold_races)
    with tempfile.TemporaryDirectory(prefix="vf-") as tmp:
        result = exercise(Path(tmp).resolve(), opts.bin_dir.resolve(), opts.rows, opts.trials,
                          opts.past_work, opts.workers, opts.local_counts)
        result["cold_races"] = opts.cold_races
        print(json.dumps(result, sort_keys=True))
