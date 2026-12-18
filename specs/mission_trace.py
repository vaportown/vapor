# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""
Trace checks for the mission actor kernel, against the five mission models
(`MissionActorStep`, `MissionActorSupervision`, `MissionActorMove`,
`MissionActorCommit`, `MissionActorDecision`).

`validate_trace.py` hands a trace here when its first line is the header
`{"trace": "mission-actor", ...}` that `vapor-sim`'s kernel simulation writes.
Every later line is one transaction (or a crash, a restart, or time passing) with
the rows it changed. The checks restate in Python, action by action, the models'
guards and safety invariants over what the trace shows; TLC does not run on the
traces, so "checked against the models" means against this restatement:

  - Continuity: each line's `from` values are the state the trace left.
  - NoStaleWriteBack: a stale commit writes nothing. An ordinary commit matches
    the revision and entry of its preparation. A successful step was prepared at
    the mission revision reconstructed before its write, including under the lock.
  - RevisionMonotonic, GenerationMonotonic: revisions and generations never fall.
  - IntentBeforeEffect: effect rows appear only in a step's commit, and the outside
    acts only on a row that is started (or unknown).
  - OperationOnce: the outside carries out each effect address at most once.
  - EffectOrder: planned -> started only by the executor's start; ok and failed
    are final.
  - FailedIsFinal: a failed row's request can no longer be taken, and a row whose
    effect ran is never failed by the kernel's own word.
  - Fence: a fence that cancelled a request fails its row `cancelled`; one that
    found the request taken never does.
  - NoStartWhileEnding: no start leaves `planned` while its mission is ending.
  - OneParent: a session is a live child of at most one row.
  - NoOrphan: a mission that ends has no live child row.
  - AnsweredOnce, WithdrawnNeverApplies, StageOrder: a Decision closes once, a
    withdrawn one is never answered, and an open one only moves to later stages.
  - PersonOnlyChoices: an answer at the person stage comes only from the person's
    answer or a step that applies one.
  - MoveCarriesEntries: a move transfers the named session and its generation
    between the two missions. It carries each waiting sequence and key to the target
    in log order, and no step consumes an entry about a child its mission does
    not hold (a carried entry is never consumed by the mission it left).
  - Crash: a crash is followed by a restart.
  - SupervisionAwake: awake time never runs backwards.

What the trace cannot show, and so is not checked here: the content of mailbox
entries (it shows only the key of the entry each step consumes and the keys a
move carries) and the issuer each carries, the grants and fuel fields, which choices are
person-only, timer due times, and the step's view. The simulation checks those
itself after every transaction.
"""

from __future__ import annotations

import re
from typing import Any, Iterable

LIVE = frozenset({"starting", "running", "paused", "stopping", "lost"})
STAGES = ["rules", "program", "manager", "person", "deadline"]
START_BEARING = frozenset({"SessionStart", "MissionStart"})
TXS = frozenset(
    {
        "admit", "route", "commit", "locked", "start", "spawn", "claim", "perform",
        "reply", "observe", "dispatch", "report", "reconcile", "move", "answer", "ask",
        "timers", "deadlines", "spend", "import", "time", "crash", "restart", "prepare",
    }
)
# The transactions that create effect rows: a step's commit.
WRITES_INTENT = frozenset({"commit", "locked"})
# The ones that may settle a started or unknown row.
SETTLES = frozenset({"reply", "observe", "commit", "locked", "answer", "start", "move", "report", "reconcile"})
# The simulator writes Debug output from Committed and Result<u64, MoveRefused>.
MOVE_REFUSED = frozenset({"Err(NoChild)", "Err(SameMission)", "Err(Moved)", "Err(Ending)", "Err(NameTaken)"})


class Violation(Exception):
    def __init__(self, step: Any, invariant: str, detail: str) -> None:
        self.step = step
        self.invariant = invariant
        self.detail = detail
        super().__init__(f"step {step}: invariant {invariant} violated: {detail}")


def _address(m: str, key: str) -> str:
    return f"mission/{m}#fx={key}"


class State:
    def __init__(self, header: dict[str, Any]) -> None:
        self.missions: dict[str, dict[str, Any]] = {
            row["m"]: {"rev": row["rev"], "status": row["status"]} for row in header.get("missions", [])
        }
        self.fx: dict[str, dict[str, Any]] = {}
        self.rows: dict[tuple[str, str], dict[str, Any]] = {}
        self.decisions: dict[str, dict[str, Any]] = {}
        self.performed: dict[str, int] = {}
        self.requests: dict[str, str] = {}
        self.awake = header.get("now", [0, 0])[0]
        self.n = header.get("n", 0)
        self.crashed = False
        self.prepared: dict[str, tuple[int, str]] = {}
        # Keys of entries a move carried out of a mission, by that mission.
        self.carried_out: set[tuple[str, str]] = set()


def _req_state(value: Any) -> str:
    if isinstance(value, dict):
        return "done"
    return value


def _numbered(out: str, name: str) -> bool:
    """A step number or move sequence is printed as a decimal u64."""
    matched = re.fullmatch(name + r"\((0|[1-9][0-9]{0,19})\)", out)
    return matched is not None and int(matched[1]) < 2**64


def _step(st: State, n: int, ev: dict[str, Any], diff: dict[str, Any]) -> None:
    """A daemon holds at most one prepared step per mission until commit or crash."""
    tx, mid, entry = ev["tx"], ev.get("m"), ev.get("entry")
    if not isinstance(mid, str) or mid not in st.missions:
        raise Violation(n, "NoStaleWriteBack", f"step for unknown mission {mid!r}")
    rev = st.missions[mid]["rev"]
    if tx == "prepare":
        if (diff or mid in st.prepared or type(ev.get("rev")) is not int or ev["rev"] != rev
                or not isinstance(entry, str) or not entry):
            raise Violation(n, "NoStaleWriteBack", f"invalid preparation for {mid} at revision {rev}")
        st.prepared[mid] = (rev, entry)
        return

    out = ev["out"]
    if tx == "locked" and mid in st.prepared:
        raise Violation(n, "NoStaleWriteBack", f"locked step bypassed a pending preparation for {mid}")
    if tx == "locked" and out == "nothing":
        if diff:
            raise Violation(n, "IntentBeforeEffect", "a lock with no prepared step wrote rows")
        return
    aborted = re.fullmatch(r'Aborted\("(?:[^"\\]|\\.)*"\)', out)
    if not aborted and out != "Stale" and not _numbered(out, "Step"):
        raise Violation(n, "TypeOK", f"unknown {tx} outcome {out!r}")
    if not isinstance(entry, str) or not entry:
        raise Violation(n, "MoveCarriesEntries", "step missing its entry key")
    prepared = ev.get("prepared_rev")
    if tx == "commit":
        # A stale commit consumes the preparation even when its revision differs.
        pending = st.prepared.pop(mid, None)
        if (type(prepared) is not int or pending != (prepared, entry)
                or type(ev.get("rev_at_commit")) is not int or ev["rev_at_commit"] != rev):
            raise Violation(n, "NoStaleWriteBack", f"{mid} commit disagrees with preparation or revision {rev}")
        if out == "Stale":
            if diff:
                raise Violation(n, "NoStaleWriteBack", f"a stale commit wrote {sorted(diff)}")
            return
    # A locked step prepares and commits in one transaction.
    if out == "Stale" or type(prepared) is not int or prepared != rev:
        raise Violation(n, "NoStaleWriteBack", f"{mid} was at revision {rev}, the {tx} reported {prepared}")
    if aborted:
        # Exhausted attempts can pause the mission and open a Decision.
        if diff.keys() - {"missions", "decisions"}:
            raise Violation(n, "IntentBeforeEffect", "an aborted step wrote other rows")
    else:
        _consumed(st, n, mid, entry)


def validate_step(st: State, ev: dict[str, Any]) -> None:
    if not isinstance(ev, dict):
        raise Violation(st.n + 1, "TypeOK", "expected a transaction record")
    n = ev.get("n")
    if type(n) is not int or n != st.n + 1:
        raise Violation(n, "TypeOK", f"line number {n} follows {st.n}")
    st.n = n
    tx = ev.get("tx")
    if not isinstance(tx, str) or tx not in TXS:
        raise Violation(n, "TypeOK", f"unknown transaction {tx!r}")
    if st.crashed != (tx == "restart"):
        raise Violation(n, "Crash", f"expected each crash and restart to be adjacent, got {tx}")
    st.crashed = tx == "crash"
    now = ev.get("now")
    if now is not None:
        if now[0] < st.awake:
            raise Violation(n, "SupervisionAwake", f"awake time fell from {st.awake} to {now[0]}")
        st.awake = now[0]
    diff = ev.get("diff", {})
    if not isinstance(diff, dict):
        raise Violation(n, "TypeOK", "expected a transaction diff")
    out = ev.get("out")
    if tx in ("commit", "locked", "move") and not isinstance(out, str):
        raise Violation(n, "TypeOK", f"{tx} needs a transaction outcome")

    if tx == "crash":
        st.prepared.clear()
    if tx in ("prepare", "commit", "locked"):
        _step(st, n, ev, diff)
    if tx == "move":
        if _numbered(out, "Ok"):
            _carried(st, n, ev)
        elif out in MOVE_REFUSED:
            if diff or ev.get("carried", []) != []:
                raise Violation(n, "MoveCarriesEntries", "a refused move changed rows or carried entries")
        else:
            raise Violation(n, "TypeOK", f"unknown move outcome {out!r}")

    for m in diff.get("missions", []):
        mid = m["m"]
        before, after = m["rev"]
        sb, sa = m["status"]
        known = st.missions.get(mid)
        if (type(after) is not int or not 0 <= after < 2**64
                or (before is not None and type(before) is not int)):
            raise Violation(n, "TypeOK", f"invalid revisions for {mid}")
        if known is None:
            if before is not None:
                raise Violation(n, "Continuity", f"{mid} appears with revision {before}")
            if tx not in WRITES_INTENT:
                raise Violation(n, "IntentBeforeEffect", f"{mid} created by {tx}")
        else:
            if before != known["rev"] or sb != known["status"]:
                raise Violation(n, "Continuity", f"{mid} was {known}, the line says {before}/{sb}")
            if after < before:
                raise Violation(n, "RevisionMonotonic", f"{mid} from {before} to {after}")
        st.missions[mid] = {"rev": after, "status": sa}

    for f in diff.get("fx", []):
        addr = _address(f["m"], f["key"])
        known = st.fx.get(addr)
        was = known["state"] if known else None
        if f["from"] != was:
            raise Violation(n, "Continuity", f"{addr} was {was}, the line says {f['from']}")
        to = f["to"]
        if was is None:
            if tx not in WRITES_INTENT:
                raise Violation(n, "IntentBeforeEffect", f"{addr} written by {tx}, not a step")
            if to not in ("planned", "ok", "failed"):
                raise Violation(n, "EffectOrder", f"{addr} created {to}")
        elif was in ("ok", "failed"):
            raise Violation(n, "EffectOrder", f"{addr} left {was} for {to}")
        elif was == "planned":
            if to == "started" and tx != "start":
                raise Violation(n, "EffectOrder", f"{addr} started by {tx}")
            if to not in ("started", "failed"):
                raise Violation(n, "EffectOrder", f"{addr} from planned to {to}")
            if to == "started" and f.get("cmd") in START_BEARING:
                status = st.missions.get(f["m"], {}).get("status")
                if status in ("ending", "ended"):
                    raise Violation(n, "NoStartWhileEnding", f"{addr} started while {f['m']} is {status}")
        elif was == "started":
            if to not in ("ok", "failed", "unknown") or tx not in SETTLES:
                raise Violation(n, "EffectOrder", f"{addr} from started to {to} by {tx}")
        elif was == "unknown":
            if to not in ("ok", "failed") or tx not in SETTLES:
                raise Violation(n, "EffectOrder", f"{addr} from unknown to {to} by {tx}")
        st.fx[addr] = {"state": to, "cmd": f.get("cmd"), "reason": f.get("reason")}

    for r in diff.get("requests", []):
        addr = r["address"]
        if _req_state(r["from"]) != _req_state(st.requests.get(addr)):
            raise Violation(n, "Continuity", f"request {addr}")
        st.requests[addr] = _req_state(r["to"])

    for p in diff.get("performed", []):
        addr = p["address"]
        count = p["count"]
        if count > 1:
            raise Violation(n, "OperationOnce", f"{addr} carried out {count} times")
        state = st.fx.get(addr, {}).get("state")
        if state not in ("started", "unknown"):
            raise Violation(n, "IntentBeforeEffect", f"{addr} carried out while its row is {state}")
        st.performed[addr] = count

    if ev.get("fence") is True:
        cancelled = [r for r in diff.get("requests", []) if r["to"] == "cancelled"]
        failed = [f for f in diff.get("fx", []) if f["to"] == "failed" and f.get("reason") == "cancelled"]
        if not cancelled or not failed:
            raise Violation(n, "Fence", "a fence that cancelled its request did not fail its row")
    if ev.get("fence") is False:
        if any(f["to"] == "failed" and f.get("reason") == "cancelled" for f in diff.get("fx", [])):
            raise Violation(n, "Fence", "a fence that found its request taken failed its row")

    for addr, row in st.fx.items():
        if row["state"] != "failed":
            continue
        if st.requests.get(addr) in ("queued", "claimed"):
            raise Violation(n, "FailedIsFinal", f"{addr} is failed and its request can still be taken")
        if st.performed.get(addr) and row.get("reason") not in ({"named": "refused"},) and tx != "commit" and tx != "locked" and tx != "answer":
            raise Violation(n, "FailedIsFinal", f"{addr} ran and was failed by {tx}")

    for r in diff.get("rows", []):
        key = (r["m"], r["name"])
        if r["from"] != st.rows.get(key):
            raise Violation(n, "Continuity", f"row {key}: was {st.rows.get(key)}, the line says {r['from']}")
        if r["to"] is None:
            st.rows.pop(key, None)
            continue
        if r["from"] is not None and r["to"]["gen"] < r["from"]["gen"]:
            raise Violation(n, "GenerationMonotonic", f"row {key} from {r['from']['gen']} to {r['to']['gen']}")
        st.rows[key] = r["to"]
    parents: dict[str, list[tuple[str, str]]] = {}
    for key, row in st.rows.items():
        if row["status"] in LIVE:
            parents.setdefault(row["child"], []).append(key)
    for child, keys in parents.items():
        if len(keys) > 1:
            raise Violation(n, "OneParent", f"{child} is a live child of {keys}")
    for m in diff.get("missions", []):
        if m["status"][1] == "ended" and m["status"][0] != "ended":
            live = [k for k, row in st.rows.items() if k[0] == m["m"] and row["status"] in LIVE]
            if live:
                raise Violation(n, "NoOrphan", f"{m['m']} ended with live children {live}")

    for d in diff.get("decisions", []):
        did = d["id"]
        known = st.decisions.get(did)
        was = [known["state"], known["stage"]] if known else None
        if (d["from"] or None) != was:
            raise Violation(n, "Continuity", f"decision {did}: was {was}, the line says {d['from']}")
        state, stage = d["to"]
        if known:
            if known["state"] != "open":
                raise Violation(
                    n,
                    "WithdrawnNeverApplies" if known["state"] == "withdrawn" else "AnsweredOnce",
                    f"decision {did} left {known['state']} for {state}",
                )
            if STAGES.index(stage) < STAGES.index(known["stage"]):
                raise Violation(n, "StageOrder", f"decision {did} went back from {known['stage']} to {stage}")
        if state == "answered":
            answer = d.get("answer") or [None, None]
            if answer[1] == "person" and tx not in ("answer", "commit", "locked"):
                raise Violation(n, "PersonOnlyChoices", f"decision {did} answered as the person by {tx}")
        st.decisions[did] = {"state": state, "stage": stage}


def _consumed(st: State, n: Any, m: str, key: Any) -> None:
    """A step consumes an entry about a child only while its mission holds the child."""
    if m == "root":
        return
    if (m, key) in st.carried_out:
        raise Violation(n, "MoveCarriesEntries", f"{m} consumed {key} after a move carried it away")
    parts = key.split("/")
    if len(parts) > 2 and parts[0] == "child" and (m, parts[1]) not in st.rows:
        raise Violation(n, "MoveCarriesEntries", f"{m} consumed {key} about a child it does not hold")


def _carried(st: State, n: Any, ev: dict[str, Any]) -> None:
    """A move carries the child's waiting entries from its old mission in log order."""
    frm = ev.get("from")
    to = ev.get("to")
    session = ev.get("session")
    if (not isinstance(frm, str) or frm not in st.missions or not isinstance(to, str) or to not in st.missions
            or frm == to or to == "root" or st.missions[to]["status"] not in ("active", "paused")
            or not isinstance(session, str) or not session.startswith("session/")):
        raise Violation(n, "MoveCarriesEntries", "invalid session, source or target for a successful move")

    # The simulator sorts row changes by mission and name, not by direction.
    # The target may previously have held a closed, earlier generation.
    changes = ev.get("diff", {}).get("rows")
    if not isinstance(changes, list) or len(changes) != 2 or not all(isinstance(r, dict) for r in changes):
        raise Violation(n, "MoveCarriesEntries", "expected the two child rows of a successful move")
    left, joined = changes
    if left.get("m") != frm:
        left, joined = joined, left
    name, child, arrival = left.get("name"), left.get("from"), joined.get("to")
    if (left.get("m") != frm or joined.get("m") != to or not isinstance(name, str) or not name
            or name != joined.get("name") or not isinstance(child, dict) or child.get("child") != session
            or child.get("status") not in ("running", "paused", "stopping", "lost")
            or "to" not in left or left["to"] is not None or "from" not in joined
            or child != st.rows.get((frm, name)) or child != arrival
            or type(child.get("gen")) is not int or type(arrival.get("gen")) is not int):
        raise Violation(n, "MoveCarriesEntries", f"rows disagree with the move of {session} from {frm} to {to}")

    def entries(field: str) -> list[tuple[int, str]]:
        rows = ev.get(field)
        if not isinstance(rows, list) or any(
            not isinstance(row, dict) or type(row.get("seq")) is not int or not 0 <= row["seq"] < 2**64
            or not isinstance(row.get("key"), str) or not row["key"].startswith(f"child/{name}/")
            for row in rows
        ):
            raise Violation(n, "MoveCarriesEntries", f"missing sequence or key in {field}")
        return [(row["seq"], row["key"]) for row in rows]

    waiting = sorted(entries("waiting"))
    carried = entries("carried")
    if carried != waiting or len({seq for seq, _ in carried}) != len(carried):
        raise Violation(n, "MoveCarriesEntries", f"expected {waiting} in log order, got {carried}")
    for _, key in carried:
        st.carried_out.add((frm, key))
        # Carried back to a mission it once left, the entry is that mission's again.
        st.carried_out.discard((to, key))


def validate_events(events: Iterable[dict[str, Any]]) -> int:
    it = iter(events)
    header = next(it, None)
    if (not isinstance(header, dict) or header.get("trace") != "mission-actor"
            or type(header.get("n")) is not int or header["n"] != 0):
        raise Violation(0, "TypeOK", "a mission trace starts with its header at step zero")
    missions = header.get("missions")
    if not isinstance(missions, list) or any(
        not isinstance(row, dict) or not isinstance(row.get("m"), str) or not row["m"]
        or type(row.get("rev")) is not int or not 0 <= row["rev"] < 2**64 or "status" not in row
        for row in missions
    ):
        raise Violation(0, "TypeOK", "invalid initial mission state")
    st = State(header)
    if len(st.missions) != len(missions):
        raise Violation(0, "TypeOK", "duplicate mission in the initial state")
    count = 0
    for ev in it:
        validate_step(st, ev)
        count += 1
    if not count:
        raise Violation(1, "TraceComplete", "a mission trace needs a step after its header")
    return count


def _expect(events: list[dict[str, Any]], step: int, invariant: str) -> None:
    try:
        validate_events(events)
    except Violation as exc:
        if exc.step != step or exc.invariant != invariant:
            raise AssertionError(
                f"expected ({step}, {invariant}), got ({exc.step}, {exc.invariant}): {exc.detail}"
            ) from exc
        return
    raise AssertionError(f"expected a {invariant} violation at step {step}, but the trace passed")


def self_test() -> int:
    m = "m_1"
    header = {"trace": "mission-actor", "n": 0, "missions": [{"m": m, "rev": 1, "status": "active"}], "now": [10, 10]}

    def fx(key: str, frm: Any, to: str, cmd: str = "SessionStop", reason: Any = None) -> dict[str, Any]:
        return {"m": m, "key": key, "cmd": cmd, "from": frm, "to": to, "reason": reason}

    def rev(a: int, b: int, sa: str = "active", sb: str = "active") -> dict[str, Any]:
        return {"m": m, "rev": [a, b], "status": [sa, sb]}

    addr = _address(m, "1:1.0")
    good = [
        header,
        {"n": 1, "tx": "locked", "m": m, "entry": "kernel/started", "out": "Step(1)",
         "prepared_rev": 1, "now": [10, 10],
         "diff": {"missions": [rev(1, 2)], "fx": [fx("1:1.0", None, "planned")]}},
        {"n": 2, "tx": "start", "now": [11, 11],
         "diff": {"missions": [rev(2, 3)], "fx": [fx("1:1.0", "planned", "started")],
                  "requests": [{"address": addr, "from": None, "to": "queued"}]}},
        {"n": 3, "tx": "prepare", "m": m, "rev": 3, "entry": "log/2", "now": [11, 11]},
        {"n": 4, "tx": "crash", "now": [11, 11]},
        {"n": 5, "tx": "restart"},
        {"n": 6, "tx": "observe", "fence": True, "now": [11, 11],
         "diff": {"missions": [rev(3, 4)], "fx": [fx("1:1.0", "started", "failed", reason="cancelled")],
                  "requests": [{"address": addr, "from": "queued", "to": "cancelled"}]}},
    ]
    validate_events(good)
    tests = 1

    _expect([header], 1, "TraceComplete")
    tests += 1

    # Do not let Python coerce a boolean or floating-point cursor into a step.
    for bad in (dict(header, n=False), dict(header, n=4), dict(header, missions=header["missions"] * 2),
                dict(header, missions=[dict(header["missions"][0], rev=True)])):
        _expect([bad, *good[1:]], 0, "TypeOK")
        tests += 1
    for bad in (dict(good[1], n=True), dict(good[1], n=1.0), dict(good[1], diff=[]), None):
        _expect([header, bad], 1, "TypeOK")
        tests += 1

    # Ordinary commits must refer to the step still held by this daemon.
    prepare = {"n": 1, "tx": "prepare", "m": m, "rev": 1, "entry": "kernel/started"}
    commit = {"n": 2, "tx": "commit", "m": m, "prepared_rev": 1, "rev_at_commit": 1,
              "entry": prepare["entry"], "out": "Step(1)", "diff": good[1]["diff"]}
    validate_events([header, prepare, commit])
    _expect([header, dict(prepare, rev=2)], 1, "NoStaleWriteBack")
    _expect([header, prepare, dict(prepare, n=2)], 2, "NoStaleWriteBack")
    _expect([header, dict(commit, n=1)], 1, "NoStaleWriteBack")
    _expect([header, prepare, dict(commit, entry="other")], 2, "NoStaleWriteBack")
    _expect([header, prepare, commit, dict(commit, n=3, prepared_rev=2, rev_at_commit=2)],
            3, "NoStaleWriteBack")
    _expect([header, prepare, {"tx": "crash", "n": 2}, {"tx": "restart", "n": 3}, dict(commit, n=4)],
            4, "NoStaleWriteBack")
    _expect([header, prepare, {"tx": "restart", "n": 2}], 2, "Crash")
    tests += 8

    # A commit cannot conceal an intervening change by making both numbers match.
    raced = [header, prepare, {"n": 2, "tx": "import", "diff": {"missions": [rev(1, 2)]}}]
    stale = dict(commit, n=3, rev_at_commit=2, out="Stale", diff={})
    validate_events(raced + [stale])
    _expect(raced + [dict(stale, diff={"missions": [rev(2, 3)]})], 3, "NoStaleWriteBack")
    _expect(raced + [dict(stale, rev_at_commit=1)], 3, "NoStaleWriteBack")
    _expect(raced + [dict(good[1], n=3, prepared_rev=2, diff={"missions": [rev(2, 3)]})],
            3, "NoStaleWriteBack")
    _expect([header, prepare, dict(raced[2], diff={"missions": [rev(1, True)]})], 2, "TypeOK")
    for claimed in (1, 2):
        forged = dict(commit, n=3, prepared_rev=claimed, rev_at_commit=claimed,
                      diff={"missions": [rev(2, 3)]})
        _expect(raced + [forged], 3, "NoStaleWriteBack")
    tests += 7

    # Both kinds of commit can abort before a step. A third failure may pause
    # the mission. Only a locked attempt may find nothing to prepare.
    for tx in ("commit", "locked"):
        prefix = [header, prepare] if tx == "commit" else [header]
        n = len(prefix)
        attempt = {"n": n, "tx": tx, "m": m, "prepared_rev": 1}
        if tx == "commit":
            attempt["rev_at_commit"] = 1
        step = dict(attempt, out="Step(1)")
        _expect(prefix + [step], n, "MoveCarriesEntries")
        _expect(prefix + [dict(step, entry="")], n, "MoveCarriesEntries")
        _expect(prefix + [dict(step, entry=prepare["entry"], out=f"Step({2**64})")], n, "TypeOK")
        tests += 3
        aborted = dict(attempt, entry=prepare["entry"], out='Aborted("step_limit")',
                       diff={"missions": [rev(1, 2, "active", "paused")]})
        validate_events(prefix + [aborted])
        _expect(prefix + [dict(aborted, prepared_rev=2)], n, "NoStaleWriteBack")
        _expect(prefix + [dict(aborted, diff=good[1]["diff"])], n, "IntentBeforeEffect")
        tests += 3
        for fields in ({}, {"out": None}, {"out": "unknown"}, {"out": "Step(1)?"}, {"out": "Aborted()"}):
            _expect(prefix + [{**attempt, "diff": good[1]["diff"], **fields}], n, "TypeOK")
            tests += 1
    idle = {"n": 1, "tx": "locked", "m": m, "out": "nothing"}
    validate_events([header, idle])
    _expect([header, dict(idle, tx="commit")], 1, "TypeOK")
    _expect([header, dict(idle, diff=good[1]["diff"])], 1, "IntentBeforeEffect")
    _expect([header, dict(good[1], prepared_rev=0)], 1, "NoStaleWriteBack")
    tests += 4

    twice = good[:3] + [
        {"n": 3, "tx": "perform", "now": [11, 11], "diff": {"performed": [{"address": addr, "count": 2}]}},
    ]
    _expect(twice, 3, "OperationOnce")
    tests += 1

    before_intent = good[:2] + [
        {"n": 2, "tx": "perform", "now": [11, 11], "diff": {"performed": [{"address": addr, "count": 1}]}},
    ]
    _expect(before_intent, 2, "IntentBeforeEffect")
    tests += 1

    reopened = good + [
        {"n": 7, "tx": "reply", "now": [12, 12], "diff": {"fx": [fx("1:1.0", "failed", "ok")]}},
    ]
    _expect(reopened, 7, "EffectOrder")
    tests += 1

    unfenced = [dict(e) for e in good]
    unfenced[6] = {**good[6], "diff": {"missions": [rev(3, 4)], "fx": [fx("1:1.0", "started", "failed", reason="cancelled")]}}
    _expect(unfenced, 6, "Fence")
    tests += 1

    ending_start = [
        header,
        {"n": 1, "tx": "locked", "m": m, "entry": "kernel/started", "out": "Step(1)",
         "prepared_rev": 1, "now": [10, 10],
         "diff": {"missions": [rev(1, 2, "active", "ending")], "fx": [fx("1:1.0", None, "planned", cmd="SessionStart")]}},
        {"n": 2, "tx": "start", "now": [10, 10],
         "diff": {"missions": [rev(2, 3, "ending", "ending")], "fx": [fx("1:1.0", "planned", "started", cmd="SessionStart")]}},
    ]
    _expect(ending_start, 2, "NoStartWhileEnding")
    tests += 1

    no_restart = good[:5] + [{"n": 5, "tx": "observe", "now": [11, 11], "diff": {}}]
    _expect(no_restart, 5, "Crash")
    tests += 1

    def row(name: str, child: str, status: str, mission: str = m) -> dict[str, Any]:
        return {"m": mission, "name": name, "from": None, "to": {"child": child, "gen": 1, "status": status}}

    two_parents = [
        header,
        {"n": 1, "tx": "locked", "m": m, "entry": "kernel/started", "out": "Step(1)",
         "prepared_rev": 1, "now": [10, 10],
         "diff": {"missions": [rev(1, 2)], "rows": [row("a", "session/s_1", "starting"), row("b", "session/s_1", "running")]}},
    ]
    _expect(two_parents, 1, "OneParent")
    tests += 1

    def dec(frm: Any, to: list[str], answer: Any = None) -> dict[str, Any]:
        return {"id": "dc_1", "from": frm, "to": to, "answer": answer}

    answered_twice = [
        header,
        {"n": 1, "tx": "ask", "now": [10, 10], "diff": {"missions": [rev(1, 2)], "decisions": [dec(None, ["open", "person"])]}},
        {"n": 2, "tx": "answer", "now": [10, 10], "diff": {"decisions": [dec(["open", "person"], ["answered", "person"], ["yes", "person"])]}},
        {"n": 3, "tx": "deadlines", "now": [10, 10], "diff": {"decisions": [dec(["answered", "person"], ["answered", "deadline"], ["no", "deadline"])]}},
    ]
    _expect(answered_twice, 3, "AnsweredOnce")
    tests += 1

    forged = answered_twice[:2] + [
        {"n": 2, "tx": "report", "now": [10, 10], "diff": {"decisions": [dec(["open", "person"], ["answered", "person"], ["yes", "person"])]}},
    ]
    _expect(forged, 2, "PersonOnlyChoices")
    tests += 1

    b, c = "m_2", "m_3"
    moved_row = {"m": m, "name": "a", "from": {"child": "session/s_1", "gen": 1, "status": "running"}, "to": None}
    joined_row = {"m": b, "name": "a", "from": None, "to": {"child": "session/s_1", "gen": 1, "status": "running"}}
    started = [
        dict(header, missions=[dict(header["missions"][0], m=mid) for mid in (m, b, c)]),
        {"n": 1, "tx": "locked", "m": m, "entry": "kernel/started", "out": "Step(1)", "prepared_rev": 1, "now": [10, 10],
         "diff": {"missions": [rev(1, 2)], "rows": [row("a", "session/s_1", "running")]}},
        {"n": 2, "tx": "move", "out": "Ok(5)", "session": "session/s_1", "from": m, "to": b, "now": [10, 10],
         "waiting": [{"seq": 7, "key": "child/a/paused/log/3"}, {"seq": 9, "key": "child/a/exited/g1"}],
         "carried": [{"seq": 7, "key": "child/a/paused/log/3"}, {"seq": 9, "key": "child/a/exited/g1"}],
         "diff": {"rows": [moved_row, joined_row]}},
    ]
    validate_events(started)
    tests += 1

    # The destination and the same live session must be visible in both rows.
    for changes in ({"from": c}, {"to": c}, {"session": "session/s_2"}, {"diff": {}}):
        _expect(started[:2] + [{**started[2], **changes}], 2, "MoveCarriesEntries")
        tests += 1
    for joined in (dict(joined_row, m=c), dict(joined_row, name="b"),
                   dict(joined_row, to=dict(joined_row["to"], gen=2)),
                   dict(joined_row, to=dict(joined_row["to"], gen=True)),
                   dict(joined_row, to=dict(joined_row["to"], child="session/s_2"))):
        wrong = dict(started[2], diff={"rows": [moved_row, joined]})
        _expect(started[:2] + [wrong], 2, "MoveCarriesEntries")
        tests += 1
    for field in ("from", "to", "session"):
        move = dict(started[2])
        del move[field]
        _expect(started[:2] + [move], 2, "MoveCarriesEntries")
        tests += 1
    empty_key = [{"seq": 7, "key": ""}]
    _expect(started[:2] + [dict(started[2], waiting=empty_key, carried=empty_key)], 2, "MoveCarriesEntries")
    _expect(started[:2] + [dict(started[2], to=m)], 2, "MoveCarriesEntries")
    _expect(started[:2] + [dict(started[2], out=f"Ok({2**64})")], 2, "TypeOK")
    tests += 3

    unordered = [dict(e) for e in started]
    unordered[2] = {**started[2], "carried": list(reversed(started[2]["carried"]))}
    _expect(unordered, 2, "MoveCarriesEntries")
    tests += 1

    kept_back = [dict(e) for e in started]
    kept_back[2] = {**started[2], "carried": []}
    _expect(kept_back, 2, "MoveCarriesEntries")
    tests += 1

    refused = dict(kept_back[2], out="Err(NameTaken)", diff={})
    validate_events(started[:2] + [refused])
    _expect(started[:2] + [dict(refused, diff=started[2]["diff"])], 2, "MoveCarriesEntries")
    _expect(started[:2] + [dict(refused, carried=started[2]["carried"])], 2, "MoveCarriesEntries")
    tests += 3
    missing_out = dict(kept_back[2])
    del missing_out["out"]
    for fields in ({}, {"out": 5}, {"out": "unknown"}, {"out": "Ok(5"}, {"out": "Err(unknown)"}):
        _expect(started[:2] + [{**missing_out, **fields}], 2, "TypeOK")
        tests += 1

    first, second = started[2]["carried"]
    for replacement in (dict(first, key="child/b/paused/log/3"), {"seq": first["seq"]}):
        _expect(started[:2] + [dict(started[2], carried=[replacement, second])], 2, "MoveCarriesEntries")
        tests += 1

    left_behind = started + [
        {"n": 3, "tx": "locked", "m": m, "entry": "child/a/exited/g1", "out": "Step(2)",
         "prepared_rev": 2, "now": [10, 10], "diff": {}},
    ]
    _expect(left_behind, 3, "MoveCarriesEntries")
    tests += 1

    back_in_time = good[:2] + [{"n": 2, "tx": "time", "now": [9, 20]}]
    _expect(back_in_time, 2, "SupervisionAwake")
    tests += 1
    return tests
