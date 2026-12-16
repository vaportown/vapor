#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Replay bounded delivery schedules against the sealed journal's SQLite view.

Run python3 specs/sealed-sync-dst.py. Labels stand for authenticated items.
The driver supplies transactions and clocks. It does not invoke Rust or a relay.
"""

import hashlib
import itertools
import sqlite3
from pathlib import Path

# spec[verify crypto.sync.column-sealed]
ROOT = Path(__file__).resolve().parents[1]
SCHEMA = (ROOT / "crates/vapor-store/src/sealed/journal.sql").read_text()
MAX = 2**53 - 1
CAP, FUTURE = 86_700_000, 172_800_000
# A1 and B1 tie on time. B2 is B's authorized terminal. F2 forks there.
# B3 can arrive after removal with an old stamp that would win on its own.
FIELDS = {
    "A1": (10, "note"), "A2": (FUTURE, "title"), "B1": (10, "note"),
    "B2": (15, "title"), "B3": (30, "note"), "F2": (15, "title"),
}


def check(condition, detail):
    if not condition:
        raise ValueError(detail)


def sha(value):
    return hashlib.sha256(value.encode()).hexdigest()


def author(label):
    return "B" if label == "F2" else label[0]


def database(schema=SCHEMA):
    db = sqlite3.connect(":memory:")
    db.execute("ATTACH DATABASE ':memory:' AS view_witness")
    db.executescript(schema)
    with db:
        db.execute("""INSERT INTO _vapor_sealed_head(id,binding,group_id,head)
                      VALUES(1,'account','group','head')""")
        db.execute("INSERT INTO view_witness.sealed_head_v1 VALUES (1, 'head')")
    return db


def put(db, label, seq, cap=CAP, counter=None, variant=""):
    ms, column = FIELDS[label]
    stamp = f"{ms:013d}0000-{sha(author(label))[:16]}"
    db.execute("INSERT INTO _vapor_sealed_item VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
               (author(label), counter or int(label[1]), sha(label + variant), label, seq,
                "personal", "mission", "d" * 64, column, stamp, ms * 10000, int(ms > cap)))


def freeze(db):
    db.execute("INSERT INTO _vapor_sealed_freeze VALUES('B',2,?)", (sha("B2"),))


def winners(db):
    # Last row for each field wins. The fixture has a single record.
    return dict(db.execute("SELECT col_name,payload FROM _vapor_sealed_valid ORDER BY col_hlc"))


def reference(labels, removed, cap):
    # Derive the result from the delivered set without the SQL hold flags,
    # sequence numbers, page boundaries, or serialized HLC ordering.
    allowed = set(labels)
    if removed:
        allowed &= {"A1", "A2"} | ({"B1", "B2"} if "B2" in allowed else set())
    order = sorted(allowed, key=lambda k: (FIELDS[k][0], sha(author(k))[:16]))
    return {FIELDS[k][1]: k for k in order if FIELDS[k][0] <= cap}


def histories():
    db = database()
    runs = prefixes = 0
    for positions in itertools.combinations(range(5), 2):
        a, b = iter(("A1", "A2")), iter(("B1", "B2", "B3"))
        log = [next(a if i in positions else b) for i in range(5)]
        for mask in range(16):
            ends = [0] + [i + 1 for i in range(4) if mask & (1 << i)] + [5]
            for cut, release in itertools.product(ends, ends):
                runs += 1
                db.execute("BEGIN")
                start = 0
                for end in ends:
                    cap = FUTURE if end >= release else CAP
                    for i in range(start, end):
                        put(db, log[i], i + 1, cap)
                    if end == cut:
                        freeze(db)
                    if end == release:
                        db.execute("UPDATE _vapor_sealed_item SET held=0 WHERE stamp<=?",
                                   (FUTURE * 10000,))
                    actual = winners(db)
                    expected = reference(log[:end], end >= cut, cap)
                    check(actual == expected, (log, ends, cut, release, end, actual, expected))
                    prefixes += 1
                    start = end
                check(actual == {"note": "B1", "title": "A2"}, actual)
                db.rollback()
    db.close()
    check((runs, prefixes) == (2720, 12160), (runs, prefixes))
    print(f"Sealed journal matched {runs} schedules and {prefixes} prefixes.")


def mutants():
    # Remove each predicate in a private copy of the production view.
    for guard, replacement, log in [
        ("i.held=0", "1", ["A1", "A2"]),
        ("t.digest=f.digest", "1", ["B1", "F2"]),
        ("t.digest=f.digest", "(t.digest IS NULL OR t.digest=f.digest)", ["B1"]),
        ("i.ictr<=f.ictr", "1", ["B1", "B2", "B3"]),
    ]:
        check(SCHEMA.count(guard) == 1, guard)
        results = []
        for schema in (SCHEMA, SCHEMA.replace(guard, replacement)):
            db = database(schema)
            for i, label in enumerate(log, 1):
                put(db, label, i)
            freeze(db)
            results.append(winners(db))
            db.close()
        check(results[0] == reference(log, True, CAP) and results[0] != results[1],
              (guard, log, results))


def rejected(try_insert):
    try:
        try_insert()
    except sqlite3.IntegrityError:
        return
    raise ValueError("Journal accepted a conflicting or out-of-range item.")


def constraints():
    db = database()
    put(db, "A1", 1)
    put(db, "A2", MAX, counter=MAX)
    rejected(lambda: put(db, "A1", 2, counter=2, variant="fork"))
    rejected(lambda: put(db, "B1", 2, counter=MAX + 1))
    rejected(lambda: put(db, "B1", MAX + 1))
    db.close()

    # Restoring a backup can fork a writer. Each local insert succeeds.
    db, replica = database(), sqlite3.connect(":memory:")
    with db:
        put(db, "A1", 1)
    db.backup(replica)
    put(db, "A2", None, FUTURE)
    put(replica, "A2", None, FUTURE, variant="restored")
    rejected(lambda: put(db, "A2", 2, FUTURE, variant="restored"))
    db.close()
    replica.close()


def interrupted(split):
    # B gets the receipt for position 3 before the page holding A2 at 2.
    db = database()
    with db:
        put(db, "A1", 1)
        db.execute("UPDATE _vapor_sealed_head SET cursor=1")
        put(db, "B1", None)
        db.execute("UPDATE _vapor_sealed_item SET server_seq=3 WHERE digest=?", (sha("B1"),))
    cursor = "SELECT cursor FROM _vapor_sealed_head"
    advance = "UPDATE _vapor_sealed_head SET cursor=3"
    db.execute(advance)
    if split:
        db.commit()
    put(db, "A2", 2)
    db.rollback()
    resumed = db.execute(cursor).fetchone()[0]
    if resumed == 1:
        with db:
            put(db, "A2", 2)
            db.execute(advance)
    check(winners(db) == {"note": "B1"}, split)
    db.execute("UPDATE _vapor_sealed_item SET held=0")
    result = (resumed, winners(db))
    db.close()
    return result


if __name__ == "__main__":
    histories()
    mutants()
    constraints()
    check(interrupted(False) == (1, {"note": "B1", "title": "A2"}), "atomic release")
    check(interrupted(True) == (3, {"note": "B1"}), "split cursor")
    print("Sealed journal caught four view mutations, conflicting writes, and a split cursor.")
