#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Replay a batch of real, synthetic Rust observations in one verified TLC process."""

from collections import Counter, defaultdict
from copy import deepcopy
from itertools import product
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

import tla2tools
from validate_trace import TraceViolation, unique_fields, validate_events

SPECS = Path(__file__).resolve().parent
# Independent of the Rust recorder. A zero-case run, a truncated prefix or
# replacing the two different negative original checks with the same input fails.
PLANS = {
    "commit": "limit grant admit commit",
    "release": "limit grant type admit renewed",
    "retire": "limit grant admit renewed",
    "recovered": "limit grant admit recovered",
    "advanced": "limit grant admit advanced",
    "recovered_advanced": "limit grant admit recovered_advanced",
    "late_timeout": "limit grant admit timeout",
    "typed_timeout": "limit grant type timeout",
    "retry_commit": "limit grant timeout grant admit commit",
    "typed_then_exhausted": "limit grant admit type timeout exhausted",
    "limit_then_typed": "limit grant limited grant type admit renewed",
    "ordered": "limit grant p1 type admit timeout p2 p1 grant admit commit",
}
INPUTS = {
    "limit_detected": ("limit", "LimitDetected"),
    "replacement_leased": ("grant", "ReplacementLeased"),
    "replacement_user_typed": ("type", "ReplacementUserTyped"),
    "replacement_admitted": ("admit", "ReplacementAdmitted"),
    "replacement_timed_out": ("timeout", "ReplacementTimedOut"),
    "replacement_limited": ("limited", "ReplacementLimited"),
    "no_account_available": ("exhausted", "NoAccountAvailable"),
}
CHECKS = {(True, False, False): "commit", (True, False, True): "renewed",
          (False, False, False): "recovered", (True, True, False): "advanced",
          (False, True, False): "recovered_advanced"}
DISPOSITIONS = {"commit_in_place_swap": "committed",
                "release_typed_replacement": "released_independent",
                "retire_untyped_replacement": "retired"}


def term(value):
    # No trace-supplied expression is copied into a module.
    if type(value) is bool:
        return "TRUE" if value else "FALSE"
    if type(value) is int and 0 <= value <= 4:
        return str(value)
    if isinstance(value, str) and re.fullmatch(r"[a-z_]+|p[12]", value):
        return json.dumps(value)
    raise ValueError(f"outside replay bounds: {value!r}")


def identify(event):
    action = event["action"]
    if action == "user_queued_prompt":
        prompt = event["prompt"]["id"]
        return prompt, f"UserQueuedPrompt({term(prompt)})"
    if action == "original_check_result":
        flags = tuple(event[k] for k in ("still_limited", "transcript_advanced", "quota_renewed"))
        return CHECKS[flags], "OriginalCheckResult(" + ", ".join(map(term, flags)) + ")"
    return INPUTS[action]


def project(records):
    """Constrain each observed transition, including the *prior* target token.

    Staging and finalizing are the only hidden actions. TLC must take Next at
    every cursor. A terminal step must bind exactly one actual disposition.
    """
    steps = []
    for row in records:
        kind, action = identify(row["input"])
        before = ["phase = " + term(row["phase_before"])]
        if kind == "grant":
            steps.append(before + [action])
            before, action = [], "StageCompleted"
        elif kind == "exhausted" or kind in CHECKS.values():
            steps.append(before + [action])
            before = []
            action = "CommitSwap" if kind == "commit" else "CompleteWithdraw"

        terminal = [e for e in row["effects"] if e["effect"] in DISPOSITIONS]
        expected = int(kind in CHECKS.values() or kind in ("timeout", "limited"))
        after = []
        if len(terminal) != expected:
            before.append("FALSE")
        for effect in terminal:
            target = (effect["new_lease"]["token"] if effect["effect"] == "commit_in_place_swap"
                      else effect["lease_token"])
            before.append("pending_lease = " + term(target))
            after.append("last_replacement_disposition' = " + term(DISPOSITIONS[effect["effect"]]))
        for field in ("swap_epoch", "active_lease", "pending_lease", "replacement_typed"):
            value = row[field]
            after.append(field + "' = " + term(0 if value is None else value))
        after.append("phase' = " + term(row["phase_after"]))
        ids = ", ".join(term(item["id"]) for item in row["queued"])
        after.append("queued_prompts' = {" + ids + "}")
        steps.append(before + [action] + after)
    return steps


def module(cases):
    lines = [
        "---- MODULE RotationReplay ----", "EXTENDS InPlaceRotation",
        "VARIABLE sample, cursor",
        f"Start == sample \\in 1..{len(cases)} /\\ cursor = 0 /\\ Init",
    ]
    for i, (_, steps, _) in enumerate(cases, 1):
        lines.append(f"Trace{i} ==")
        for n, guards in enumerate(steps):
            body = " /\\ ".join(guards)
            lines.append(f"    \\/ (cursor = {n} /\\ {body} /\\ cursor' = {n + 1})")
    lines.append("Advance ==")
    for i in range(1, len(cases) + 1):
        lines.append(f"    \\/ (sample = {i} /\\ UNCHANGED sample /\\ Trace{i} /\\ Next)")
    return "\n".join([*lines, "====", ""])


def run_tlc(cases, work):
    jar = Path(os.environ.get("TLA2TOOLS_JAR", "~/.local/share/tla2tools.jar")).expanduser().resolve()
    tla2tools.verify_jar(jar)
    shutil.copyfile(SPECS / "InPlaceRotation.tla", work / "InPlaceRotation.tla")
    cfg = (SPECS / "InPlaceRotation.cfg").read_text().replace(
        "SPECIFICATION Spec", "INIT Start\nNEXT Advance")
    (work / "RotationReplay.cfg").write_text(cfg)
    (work / "RotationReplay.tla").write_text(module(cases))
    proc = subprocess.run([
        "java", "-Djava.awt.headless=true", "-Xmx512m", "-XX:+UseParallelGC", "-cp", str(jar),
        "tlc2.TLC", "-deadlock", "-workers", "1", "-checkpoint", "0", "-cleanup",
        "-noGenerateSpecTE", "-dump", "prefixes.dump", "RotationReplay.tla",
    ], cwd=work, timeout=90, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if proc.returncode or "Model checking completed. No error" not in proc.stdout:
        raise RuntimeError(proc.stdout[-4000:])

    # Completion of TLC alone says nothing about whether a trace matched.
    # Require every prefix of each good case, and the exact last good cursor
    # before each deliberately corrupted observation.
    (dump,) = work.glob("prefixes.dump*")
    seen = defaultdict(set)
    for block in re.split(r"(?m)^State \d+:\s*", dump.read_text())[1:]:
        sample = int(re.search(r"\bsample = (\d+)", block)[1])
        cursor = int(re.search(r"\bcursor = (\d+)", block)[1])
        seen[sample].add(cursor)
    if set(seen) != set(range(1, len(cases) + 1)):
        raise ValueError("missing or unexpected replay sample")
    for i, (name, steps, end) in enumerate(cases, 1):
        if seen[i] != set(range(end + 1)):
            raise ValueError(f"{name}: expected 0..{end}, reached {sorted(seen[i])}")
        print(f"{name}: matched {end}/{len(steps)} model steps")


def fault_cases(good):
    # Change real observations, never the expected Rust behavior. These
    # corruptions must also be impossible at the precise cursor in TLC.
    rows = deepcopy(good["commit"])
    rows[-1]["input"] = good["recovered_advanced"][-1]["input"]
    yield "commit after recovery and progress", rows, "NoStaleOriginalStop"
    for name in ("release", "typed_timeout", "typed_then_exhausted"):
        rows = deepcopy(good[name])
        index = next(i for i, row in enumerate(rows)
                     if any(e["effect"] == "release_typed_replacement" for e in row["effects"]))
        rows = rows[:index + 1]
        rows[-1]["effects"][0]["effect"] = "retire_untyped_replacement"
        rows[-1]["effects"][0]["discard_handoff_id"] = "id-2"
        yield "wrong disposition " + name, rows, "KeepTypedReplacement"
    for name in ("release", "retire", "typed_timeout", "commit"):
        rows = deepcopy(good[name])
        for effect in rows[-1]["effects"]:
            if effect["effect"] == "commit_in_place_swap":
                effect["new_lease"]["token"] = 1
            elif effect["effect"] in DISPOSITIONS:
                effect["lease_token"] = 1
        yield "wrong target " + name, rows, (
            "CommitInPlaceSwap" if name == "commit" else "KeepTypedReplacement")
    for duplicate in (False, True):
        rows = deepcopy(good["typed_timeout"])
        effects = rows[-1]["effects"]
        if duplicate:
            effects.insert(0, effects[0])
        else:
            effects.pop(0)
        yield ("duplicate" if duplicate else "missing") + " cleanup", rows, "Effects"
    rows = deepcopy(good["late_timeout"])
    rows[-1]["phase_after"] = "running"
    yield "wrong retry phase", rows, "Next"


def check_fault(rows, step, rule, count):
    try:
        validate_events(rows, count)
    except TraceViolation as exc:
        if (exc.step, exc.invariant) != (step, rule):
            raise
        return
    raise ValueError(f"expected {rule} at step {step}")


def replay(raw):
    good, cases = {}, []
    for line in raw.splitlines():
        name, rows = json.loads(line, object_pairs_hook=unique_fields)
        if name in good or name not in PLANS:
            raise ValueError(f"unexpected or duplicate case {name}")
        plan = PLANS[name].split()
        validate_events(rows, len(plan))
        if [identify(r["input"])[0] for r in rows] != plan:
            raise ValueError(f"{name}: wrong stimulus")
        steps = project(rows)
        good[name] = rows
        cases.append((name, steps, len(steps)))
    if good.keys() != PLANS.keys():
        raise ValueError(f"missing histories: {PLANS.keys() - good.keys()}")

    for name, rows, rule in fault_cases(good):
        check_fault(rows, len(rows), rule, len(rows))
        steps = project(rows)
        cases.append((name, steps, len(steps) - 1))

    # The model projects the lease to its token. Corrupt every copy together
    # so comparing input to output cannot by itself catch a broken identity.
    for field, value, rule in (
        ("host_id", "other", "StageReplacement"),
        ("tier", "unknown", "TypeOK"),
        ("provider", "unknown", "TypeOK"),
        ("source_provider", "codex", "StageReplacement"),
    ):
        rows = deepcopy(good["commit"])
        grant, staged = rows[1]["input"], rows[1]["effects"][0]
        if field == "source_provider":
            for record in (grant, staged):
                record["handoff"][field] = value
        else:
            for lease in (grant["lease"], staged["lease"], rows[-1]["effects"][1]["new_lease"]):
                lease[field] = value
            if field == "provider":
                for record in (grant, staged):
                    record["handoff"]["target_provider"] = value
        check_fault(rows, 2, rule, len(rows))
    retry = good["retry_commit"][3]
    if retry["input"]["lease"]["provider"] == retry["active_before"]["provider"]:
        raise ValueError("retry_commit must reach a cross-provider handoff")

    # The set abstraction in TLC cannot establish order or deduplication of
    # prompt bodies. The effect check compares the first payload for each ID.
    rows = deepcopy(good["ordered"])
    count = len(rows)
    check_fault(rows[:-1], count, "TraceComplete", count)
    prompts = rows[-1]["effects"][1]["deliver_prompts"]
    prompts[1], prompts[2] = prompts[2], prompts[1]
    check_fault(rows, count, "CommitInPlaceSwap", count)
    rows = deepcopy(good["retry_commit"])
    rows[2]["effects"][1]["exclude"].pop()
    check_fault(rows, 3, "ExcludeTried", len(rows))
    rows = deepcopy(good["commit"])
    del rows[-1]["effects"]
    check_fault(rows, len(rows), "TypeOK", len(rows))
    with tempfile.TemporaryDirectory() as work:
        run_tlc(cases, Path(work))
    return {"histories": len(good), "rejected": len(cases) - len(good)}


FLAGS = ("still_limited", "transcript_advanced", "quota_renewed")
# What a complete run reaches. A recorder that skips histories would otherwise pass.
EXPECTED = {
    "reducer": {"histories": 594, "steps": 5103, "commits": 72, "withdrawals": 504,
                "exhausted": 18, "recovered_advanced": 72},
    "tlc": {"histories": 12, "rejected": 11},
}


def histories():
    """One limit, at most one failed candidate, then exhaustion or an original check."""
    failures = [""] + [" ".join(filter(None, steps)) for steps in product(
        ["grant"], ["", "type"], ["", "admit"], ["timeout", "limited"])]
    for queue, failure in product(["", "p1 p2 p1"], failures):
        prefix = " ".join(filter(None, ["limit", queue, failure]))
        yield prefix + " exhausted"
        for provider, typed, bits in product(["grant", "cross"], ["", " type"], product("01", repeat=3)):
            yield f"{prefix} {provider}{typed} admit {''.join(bits)}"


def stimulus(row):
    event = row["input"]
    if event["action"] == "original_check_result":
        return "".join(str(int(event[k])) for k in FLAGS)
    if event["action"] == "replacement_leased":
        return {"claude": "grant", "codex": "cross"}[event["lease"]["provider"]]
    return identify(event)[0]


def matrix(raw, plans):
    """Count only reached inputs. Check the shortest histories first for a usable witness."""
    counts = Counter()
    lines = raw.splitlines()
    if not plans or len(lines) != len(plans):
        raise ValueError(f"expected {len(plans)} histories, got {len(lines)}")
    for plan, line in zip(plans, lines):
        name, rows = json.loads(line, object_pairs_hook=unique_fields)
        actions = plan.split()
        if name != plan:
            raise ValueError(f"expected history {plan}, got {name}")
        try:
            validate_events(rows, len(actions))
        except TraceViolation as exc:
            prefix = " ".join(actions[:exc.step])
            raise ValueError(f"{prefix}: {exc}") from exc
        if (rows[0]["active_before"]["provider"] != "claude"
                or [stimulus(row) for row in rows] != actions):
            raise ValueError(f"{plan}: wrong stimulus")
        effects = {e["effect"] for e in rows[-1]["effects"]}
        counts["commits"] += int("commit_in_place_swap" in effects)
        counts["withdrawals"] += int(bool(effects.intersection(DISPOSITIONS.keys() - {"commit_in_place_swap"})))
        counts["exhausted"] += int(actions[-1] == "exhausted")
        counts["recovered_advanced"] += int(actions[-1] == "010")
        counts["steps"] += len(rows)
    return {"histories": len(lines), **counts}


if __name__ == "__main__":
    start = time.monotonic()
    command = ["cargo", "run", "--locked", "--quiet", "-p", "vapor-core", "--example", "rotation_traces"]
    output = subprocess.check_output(command, cwd=SPECS.parent, timeout=360, text=True)
    plans = sorted(histories(), key=lambda s: (len(s.split()), s))
    generated = subprocess.check_output(command + ["--", "--plans"], input="\n".join(plans),
                                        cwd=SPECS.parent, timeout=360, text=True)
    built = time.monotonic()
    facts = {"reducer": matrix(generated, plans), "tlc": replay(output)}
    if facts != EXPECTED:
        raise SystemExit(f"The replay reached {facts}, not {EXPECTED}.")
    print(json.dumps(facts, sort_keys=True))
    print(f"Build and record {built - start:.1f}s, validate and replay {time.monotonic() - built:.1f}s")
