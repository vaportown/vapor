# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Keep a synthetic tool call open through a correction and a live stop."""
import json
import os
from pathlib import Path
import time


def correct(home, source, rows):
    answer = rows[1]["message"]
    answer.update(stop_reason="tool_use", content=[dict(type="tool_use", id="t1", name="Read", input={})])
    answer["usage"]["input_tokens"] = 200000
    raw = "".join(json.dumps(row) + "\n" for row in rows).encode()
    source.write_bytes(raw)
    (home / "turn-source").write_text(str(source))
    before = source.stat()
    # Wait for the actual reader to price the lower amount. No clock-based
    # assumption about how soon after launch the host first observes a row.
    deadline = time.monotonic() + 30
    while not (home / "observed-300000000").exists():
        assert time.monotonic() < deadline, "the host missed the open turn"
        time.sleep(0.025)
    needle = b'"input_tokens": 200000'
    assert raw.count(needle) == 1
    with source.open("r+b") as out:
        out.seek(raw.index(needle) + len(needle) - 6)
        out.write(b"4")
    os.utime(source, ns=(before.st_atime_ns, before.st_mtime_ns))
    after = source.stat()
    assert (after.st_size, after.st_mtime_ns) == (before.st_size, before.st_mtime_ns)


# spec[verify mission.fuel.stop]
def settle(home, run, view, history, eventually):
    def pending():
        passes = history()
        return passes if len(passes) == 3 and passes[0]["estimated_settlement"] else None

    passes = eventually(pending, "the open turn did not leave a hold", 75)
    assert not (home / "continued-after-crossing").exists()
    assert (run / "finished").read_text() == "failed"
    assert (run / "fuel-stop").read_text() == f"{run.name}/" + (run / "wrapper").read_text()
    assert passes[0]["id"] == run.name and passes[0]["actual_microfuel"] is None
    assert passes[0]["fuel_stop_requested"] is True
    result = passes[0]["checkpoint"]["result"]
    assert result.startswith("Vapor requested a stop") and "fuel budget" in result
    state = view()
    assert state["last_result"] == result and state["brief"]["wake"] == {"kind": "manual"}
    earlier = sum(p["actual_microfuel"] for p in passes[1:])
    balance = state["brief"]["capacity_microfuel"] - earlier - 500_000_000
    assert state["balance_microfuel"] == balance < 0 and not state["active_run_id"]
    assert len((home / "wrappers").read_text().splitlines()) == 3
    # Complete the call after exit. The host must replace its hold with
    # the final charge for the same pass, without starting another one.
    assert (home / "read-open-turn").exists()
    source = Path((home / "turn-source").read_text())
    event = json.loads(source.read_text().splitlines()[-1])
    ident = event["sessionId"]
    common = dict(sessionId=ident, timestamp=event["timestamp"])
    tool = dict(**common, type="user", uuid="returned-" + ident, message={
        "role": "user", "content": [dict(type="tool_result", tool_use_id="t1", content="ok")]})
    end = dict(**common, type="assistant", uuid="ended-" + ident, message={
        "id": "late-" + ident, "model": "claude-fable-5", "usage": {"input_tokens": 100, "output_tokens": 10},
        "stop_reason": "end_turn", "content": [dict(type="text", text="Delayed.")]})
    with source.open("a") as out:
        out.write(json.dumps(tool) + "\n" + json.dumps(end) + "\n")
    (home / "closed-turn").touch()

    def settled():
        rows = history()
        assert len(rows) == 3 and rows[0]["id"] == run.name
        return rows[0] if not rows[0]["estimated_settlement"] else None

    final = eventually(settled, "the host did not settle the delayed receipt", 60)
    assert final["actual_microfuel"] == 500_150_000
    assert final["fuel_stop_requested"] is True and final["checkpoint"]["result"] == result
    state = view()
    assert state["balance_microfuel"] == balance - 150_000 and not state["active_run_id"]
    assert len((home / "wrappers").read_text().splitlines()) == 3
    print("An open turn rose from 300 to 500 fuel at fixed size and time. "
          "The wrapper stopped, the host held 500, and the same pass settled at 500.15.")
