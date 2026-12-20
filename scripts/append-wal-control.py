#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Time small durable commits separately from the Vapor event log."""

from contextlib import closing
from pathlib import Path
import sqlite3
import sys
from time import perf_counter_ns


def measure(folder):
    # Reserve a fresh file even if the caller supplies a nonempty directory.
    path = folder / "control.db"
    path.touch(exist_ok=False, mode=0o600)
    with closing(sqlite3.connect(path, isolation_level=None)) as db:
        if db.execute("PRAGMA journal_mode=WAL").fetchone() != ("wal",):
            raise RuntimeError("WAL unavailable")
        db.execute("PRAGMA synchronous=FULL")
        db.execute("CREATE TABLE sample (n INTEGER PRIMARY KEY)")
        times = []
        for i in range(32 + 256):
            start = perf_counter_ns()
            db.execute("INSERT INTO sample DEFAULT VALUES")
            if i >= 32:
                times.append((perf_counter_ns() - start) / 1000)
    times.sort()
    return times[len(times) * 95 // 100], times[len(times) * 99 // 100]


if __name__ == "__main__":
    p95, p99 = measure(Path(sys.argv[1]))
    print(f"256 single-row commits with FULL sync, p95 {p95:.2f} us, p99 {p99:.2f} us")
