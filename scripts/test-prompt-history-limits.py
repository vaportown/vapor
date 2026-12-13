# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check the bytes sent to the local History client without opening a host."""
import json
from pathlib import Path
import random
import runpy
import subprocess
from unittest.mock import patch

helper = runpy.run_path(str(Path(__file__).with_name("backfill-prompt-history.py")))
send = helper["send_history"]
calls = []


def client(argv, *, input, **_):
    assert argv[:2] == ["vapor", "history"] and argv[3:] == ["--batch-stdin"]
    assert len(input) <= min(send.__globals__["MAX_HISTORY_BODY"], 5 * 1024 * 1024)
    packet = json.loads(input)
    assert packet["session_id"] == session and packet["project"] == "demo"
    rows = packet["changes"]
    assert len(rows) <= 64
    calls.append((argv[2], rows))
    # A suppression can also remove a summary.
    changed = sum(2 if row["action"] == "suppress" else 1 for row in rows)
    return subprocess.CompletedProcess(argv, 0, json.dumps({"changed": changed}))


def change(i, text):
    return dict(action="upsert", kind="prompt", exchange_id=f"e_{i:024x}",
                started_at_secs=100 + i, text=text)


def submit(rows, apply=False):
    calls.clear()
    packet = dict(session_id=session, project="demo", changes=rows)
    return send("vapor", packet, apply=apply)


def reject(rows):
    try:
        submit(rows, apply=True)
    except RuntimeError:
        return
    raise AssertionError("Expected refusal")


session = "codex:" + "1" * 24
small = [change(i, "What changed?") for i in range(64)]
large = [change(i, '雪"\\' * 12000) for i in range(64)]
large[0] = dict(action="suppress", exchange_id=large[0]["exchange_id"])
with patch.object(subprocess, "run", client):
    assert submit([]) == 0 and calls == [("plan", [])]
    assert submit(small) == 64 and calls == [("plan", small)]
    extra = small + [change(64, "One more")]
    assert submit(extra) == 65
    assert [row for _, part in calls for row in part] == extra
    for apply in [False, True]:
        assert submit(large, apply) == 65
        assert len(calls) > 1
        assert all(mode == ("apply" if apply else "plan") for mode, _ in calls)
        assert [row for _, part in calls for row in part] == large
    reject(large[:-1] + [change(0, "Conflict")])
    assert not calls
    reject(large[:-1] + [change(63, "é" * 32769)])
    assert not calls
    one = change(0, "é" * 32768)
    assert submit([one]) == 1
    packet = dict(session_id=session, project="demo", changes=[one])
    limit = len(json.dumps(packet, ensure_ascii=False).encode())
    with patch.dict(send.__globals__, MAX_HISTORY_BODY=limit):
        assert submit([one]) == 1
    with patch.dict(send.__globals__, MAX_HISTORY_BODY=limit - 1):
        reject([one])
        assert not calls
    # A page fits iff its largest single change fits. Include JSON escapes,
    # multi-byte characters, and count boundaries independent of the byte cap.
    rng = random.Random(43017)
    for _ in range(128):
        rows = [change(i, "".join(rng.choices('a"\n\x01\\é𝄞雪', k=rng.randint(1, 88))))
                for i in range(rng.choice([1, 2, 7, 63, 64, 65]))]
        largest = max(len(json.dumps(dict(session_id=session, project="demo", changes=[row]),
                                     ensure_ascii=False).encode()) for row in rows)
        limit = rng.choice([largest - 1, largest, largest + 1, largest * 4])
        with patch.dict(send.__globals__, MAX_HISTORY_BODY=limit):
            if limit < largest:
                reject(rows)
                assert not calls
            else:
                assert submit(rows) == len(rows)
                assert [row for _, part in calls for row in part] == rows

# Stop on an interrupted request. A retry can encounter committed IDs.
seen = set()
fail = True


def interrupted(argv, **options):
    result = client(argv, **options)
    if fail and len(calls) == 2:
        return subprocess.CompletedProcess(argv, 1, b"")
    before = len(seen)
    seen.update(row["exchange_id"] for row in calls[-1][1])
    return subprocess.CompletedProcess(argv, result.returncode, json.dumps({"changed": len(seen) - before}))


with patch.object(subprocess, "run", interrupted):
    reject(extra)
    assert len(calls) == 2 and 0 < len(seen) < len(extra)
    committed = len(seen)
    # The same request succeeds after the host has recovered.
    fail = False
    assert submit(extra, apply=True) == len(extra) - committed
    assert submit(extra, apply=True) == 0
    assert len(seen) == len(extra)

for response in [None, {}, {"changed": True}, {"changed": -1}, {"changed": 1.5}]:
    with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0, json.dumps(response))):
        reject(small)
print("Verified History request limits, modes, order, duplicate rejection, and change counts.")
