#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""[field.project] Check disposable CLI histories and Rust store transitions in Blood."""

import concurrent.futures
import itertools
import json
import os
from pathlib import Path
import runpy
import shutil
import signal
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
GATE = runpy.run_path(str(ROOT / "scripts/check-blood.py"))
DEBUG = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve() / "debug"
FIELD = (DEBUG / "vapor-field").resolve()
FILES = ("left", "right")
NAMES = ("", "alpha", "beta", "pair")
TITLE = "[field.project] observed "


def acquire(client):
    args = ["--as", NAMES[client], "work", "files", "Update the files"]
    for bit, name in enumerate(FILES):
        if (1 << bit) & client:
            args += ["--file", name]
    return args


def request(home, folder, args):
    env = dict(HOME=str(home), TMPDIR=str(home), PATH=os.defpath, DO_NOT_TRACK="1")
    return dict(args=[FIELD, *args, "--json"], cwd=folder, env=env)


def run(home, folder, args):
    result = subprocess.run(**request(home, folder, args), capture_output=True, text=True, timeout=30)
    assert result.returncode in (0, 1), result.stderr
    return result.returncode, json.loads(result.stderr if result.returncode else result.stdout)


def lose_reply(command, read):
    # Fill a private pipe so the writer cannot return its reply. Wait for
    # another process to see the commit, then interrupt only this writer.
    reader, writer = os.pipe()
    try:
        os.set_blocking(writer, False)
        for block in (b"x" * 4096, b"x"):
            try:
                while os.write(writer, block):
                    pass
            except BlockingIOError:
                pass
        os.set_blocking(writer, True)
        with subprocess.Popen(**command, stdout=writer, stderr=subprocess.DEVNULL) as child:
            try:
                limit = time.monotonic() + 30
                while child.poll() is None and time.monotonic() < limit:
                    observed = read()
                    if observed[3] != 1:  # Both files began at revision one.
                        break
                else:
                    raise AssertionError("No committed change with a blocked reply")
            finally:
                child.kill()
        assert child.returncode == -signal.SIGKILL
        return observed
    finally:
        os.close(reader)
        os.close(writer)


def cursors(root):
    # Each invocation reopens SQLite. Copy the closed store after the first
    # inventory, keeping the project path identical across all five histories.
    folder = root / "project"
    (folder / ".git").mkdir(parents=True)
    homes = [root / f"copy{i}" for i in range(5)]
    homes[0].mkdir()

    def call(index, *args):
        code, msg = run(homes[index], folder, args)
        assert not code, msg
        return msg

    work = ["--as", "pair", "work", "files", "Edit files"]
    paths = [arg for i in range(27) for arg in ("--file", f"file{i}")]
    ids = [r["id"] for r in call(0, *work, *paths)["entries"]]
    assert len(set(ids)) == 27
    first, tokens, inventories = [], [], []
    for i in range(5):
        if i:
            shutil.copytree(homes[0], homes[i])
        if i in (1, 2, 3):
            # Two renewals can have the same sequence and different events.
            action = "done" if i == 3 else "renew"
            call(i, "--as", "pair", action, f"{ids[i-1]}:1")
        if i == 4:
            call(i, *work, "--file", "extra")
        page = call(i, "status")
        next_page = page["status"]["next"]
        assert next_page and page["status"]["cursor"] is None
        last = call(i, "status", "--next", next_page)
        cursor = last["status"]["cursor"]
        assert cursor and last["status"]["next"] is None
        all_rows = page["entries"] + last["entries"]
        view = {r["id"]: r["revision"] for r in all_rows}
        assert len(view) == len(all_rows) == 27 - (i == 3) + (i == 4)
        first.append(page["entries"])
        tokens.append((cursor, next_page))
        inventories.append(view)

    accepted = []
    for source, target in itertools.product(range(5), repeat=2):
        for option, token in zip(("--after", "--next"), tokens[source]):
            code, page = run(homes[target], folder, ["status", option, token])
            if code:
                assert page.get("error"), page
            elif option == "--next":
                assert not page["more"] and page["status"]["cursor"] == tokens[source][0]
                rows = first[source] + page["entries"]
                assert len(rows) == len(inventories[source])
                assert {r["id"]: r["revision"] for r in rows} == inventories[source]
            else:
                assert not page["more"]
                view = inventories[source].copy()
                for removed in page["status"]["removed"]:
                    del view[removed]
                view.update((r["id"], r["revision"]) for r in page["entries"])
                assert view == inventories[target]
            accepted.append(int(not code))
    for args in [("--file", "extra", "--after", tokens[0][0]),
                 ("--next", tokens[0][0]), ("--after", "invalid")]:
        code, msg = run(homes[0], folder, ["status", *args])
        assert code and msg.get("error")
    return accepted


def trial(home, changing, order, concurrent_start, interrupt=False):
    folder = home / "board"
    (folder / ".git").mkdir(parents=True)
    start = time.monotonic_ns()
    barrier = threading.Barrier(len(order), timeout=30)

    def call(args):
        code, msg = run(home, folder, args)
        assert bool(code) == bool(msg.get("conflicts")), msg
        return msg

    assert not call(["status"])["entries"]
    ids = {}
    if changing:
        ids = {row["file"]: row["id"] for row in call(acquire(3))["entries"]}
        assert set(ids) == set(FILES)

    def command(op):
        if op == 0:
            return ["status"]
        if not changing:
            return acquire(op)
        action = "renew" if op == 1 else "done"
        return ["--as", NAMES[3], action, *(f"{ids[f]}:1" for f in FILES), "--key", action]

    def observe(op, msg):
        conflicts = msg.get("conflicts", [])
        if changing:
            if conflicts:
                assert op and [c["id"] for c in conflicts] == [ids[f] for f in FILES]
                reason, = {c["kind"] for c in conflicts}
                return {"stale": 1, "ended": 2}[reason]
            rows = msg["entries"]
            if op == 0 and not rows:
                return 0
            assert len(rows) == 2 and {r["file"]: r["id"] for r in rows} == ids
            assert all(r["session"] == "local:pair" for r in rows)
            revision, = {r["revision"] for r in rows}
            if op:
                assert revision == (2 if op == 1 else 1)
                assert all((r["ended"] is not None) == (op == 2) for r in rows)
                return 0
            assert revision in (1, 2)
            return revision

        if conflicts:
            assert op and all(c["kind"] == "reserved" for c in conflicts)
            rows = [c["entry"] for c in conflicts]
        else:
            rows = msg["entries"]
        assert len({r["file"] for r in rows}) == len(rows)
        answer = 0
        for row in rows:
            side = FILES.index(row["file"])
            assert not op or op & (1 << side)
            assert row["kind"] == "work" and row["revision"] == 1
            name = row["session"]
            assert name.startswith("local:")
            owner = NAMES.index(name[6:])
            assert owner & (1 << side)
            if op and not conflicts:
                assert owner == op
            answer |= owner << (2 * side)
        if op and not conflicts:
            assert len(rows) == op.bit_count()
            return 0
        return answer

    def invoke(op, sync=False):
        args = command(op)
        if sync:
            barrier.wait()
        begin = time.monotonic_ns() - start
        msg = call(args)
        end = time.monotonic_ns() - start
        return begin, end, op, observe(op, msg)

    if interrupt:
        first, status, other = order
        assert changing and status == 0 and not concurrent_start
        begin = time.monotonic_ns() - start
        observed = lose_reply(request(home, folder, command(first)), lambda: invoke(0))
        # The first operation has no return time. Blood can include it or
        # omit it, but must explain the read and the other writer's reply.
        calls = [(begin, None, first, 0), observed, invoke(other)]
    elif concurrent_start:
        with concurrent.futures.ThreadPoolExecutor(max_workers=len(order)) as pool:
            calls = list(pool.map(lambda op: invoke(op, True), order))
    else:
        calls = [invoke(op) for op in order]
    calls.sort()
    calls.append(invoke(0))
    if changing:
        # Reopen, repeat the identical request, and check the recovered
        # receipt without allowing another transition.
        winner, = [op for _, _, op, result in calls if op and not result]
        again = call(command(winner))
        assert again["replayed"] and observe(winner, again) == 0
        assert invoke(0)[3] == calls[-1][3]
    return calls


def history_test(index, changing, calls):
    name = TITLE + f"history {index}"
    output = [f'test "{name}" {{', '    let calls: Vec<verify.Call<FieldCall>> = [']
    for i, (begin, end, wanted, seen) in enumerate(calls):
        assert begin >= 0 and 0 <= wanted <= 3 and 0 <= seen <= 15
        if end is None:
            assert changing and wanted in (1, 2) and seen == 0
            call = f"indeterminate<FieldCall>({i}, {begin}, 0"
        else:
            assert begin < end
            call = f"completed<FieldCall>({i}, {begin}, {end}, 0"
        output.append(f"        verify.Call.{call}, "
                      f"FieldCall {{ wanted: {wanted}, observed: {seen} }}),")
    output += ["    ]", f"    field_history({str(changing).lower()}, calls)", "}"]
    return name, "\n".join(output)


def store_test(trace, accepted):
    # Only checked integers enter the test source. The checker must visit
    # every populated row and reject the unused sentinel if a row is missing.
    cells = [255] * (9 * 32 * 4)
    assert len(trace["changes"]) == 207
    for a, b, op, row in trace["changes"]:
        assert all(type(n) is int for n in [a, b, op, *row])
        assert 0 <= a <= 2 and 0 <= b <= 2 and 0 <= op < 32
        assert len(row) == 4 and all(0 <= n <= 3 for n in row)
        pos = ((a * 3 + b) * 32 + op) * 4
        assert cells[pos] == 255
        cells[pos:pos+4] = row
    checks = trace["evidence"]
    assert len(checks) == 256 and all(type(n) is bool for n in checks)
    assert len(accepted) == 50 and all(type(b) is int and b in (0, 1) for b in accepted)
    name = TITLE + "SQLite results"
    return name, (f'test "{name}" {{\n'
                  f'    field_store({cells})\n'
                  f'    field_evidence({list(map(int, checks))})\n'
                  f'    field_cursors({accepted})\n}}')


def main():
    if not __debug__:
        raise SystemExit("Enable Python assertions.")
    records = subprocess.check_output([DEBUG / "examples/field_trace"], timeout=120)
    with tempfile.TemporaryDirectory() as tmp:
        private = Path(tmp)
        tests = dict([store_test(json.loads(records), cursors(private / "restore"))])
        shutil.copytree(ROOT / "blood", private / "blood",
                        ignore=shutil.ignore_patterns(".blood", "target"))
        for changing in (False, True):
            for order in itertools.permutations(range(3 if changing else 4)):
                for sync in (False, True):
                    calls = trial(private / str(len(tests)), changing, order, sync)
                    name, body = history_test(len(tests), changing, calls)
                    tests[name] = body
        for order in [(1, 0, 2), (2, 0, 1)]:
            calls = trial(private / str(len(tests)), True, order, False, interrupt=True)
            name, body = history_test(len(tests), True, calls)
            tests[name] = body
        assert len(tests) == 63
        source = private / "blood/policy/observed_tests.blood"
        source.write_text("namespace vaporpolicy\n\n" + "\n\n".join(tests.values()) + "\n")
        for engine in (["--engine", "vm"], ["--engine", "native", "--release"]):
            data = GATE["test"]("policy", "-k", TITLE, *engine, cwd=private / "blood")
            GATE["check_report"](data, {"vaporpolicy." + t for t in tests})
            print(f"{engine[1]} passed 62 histories, 50 cursors, 207 changes, and 256 replay checks.")


if __name__ == "__main__":
    main()
