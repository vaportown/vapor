#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check complete synthetic rotation observations or mission-actor traces.

For rotation, supply one --expected-steps N per file from the producer, never
from wc -l. A valid prefix cannot prove completeness. The Python check covers
ordered effects and payloads. rotation-replay.py also intersects a fixed set of
observations with the TLA+ next-state relation using TLC.
"""

from __future__ import annotations

import argparse
from copy import deepcopy
from dataclasses import dataclass, field
import json
from pathlib import Path
import sys
from typing import Any

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import mission_trace  # noqa: E402


class TraceViolation(Exception):
    """Raised when a trace step violates the TLA+ spec or an invariant."""

    def __init__(self, step: Any, invariant: str, detail: str) -> None:
        self.step = step
        self.invariant = invariant
        self.detail = detail
        super().__init__(f"step {step}: invariant {invariant} violated: {detail}")


def u64(value):
    return type(value) is int and 0 <= value < 2**64


def token(lease):
    return None if lease is None else lease["token"]


PROVIDERS = ("claude", "codex", "antigravity")


def valid_lease(lease):
    return (isinstance(lease, dict) and u64(lease.get("token")) and lease["token"] > 0
            and all(isinstance(lease.get(k), str) and lease[k]
                    for k in ("session_id", "host_id", "account_id"))
            and lease.get("provider") in PROVIDERS
            and lease.get("tier") in ("frontier", "standard", "hydrogen")
            and u64(lease.get("acquired_at_secs")) and u64(lease.get("expires_at_secs"))
            and lease["acquired_at_secs"] < lease["expires_at_secs"])


def valid_watermark(mark):
    return mark is None or (isinstance(mark, dict) and isinstance(mark.get("path"), str)
                            and u64(mark.get("inode")) and u64(mark.get("byte_len")))


def valid_handoff_payload(bundle):
    """Check the portable fields before comparing the grant and the staged copy."""
    turns = bundle.get("recent_turns")
    return (isinstance(bundle.get("cwd"), str) and isinstance(bundle.get("redacted_screen_tail"), str)
            and isinstance(bundle.get("continuation_prompt"), str)
            and all(k in bundle and (bundle[k] is None or isinstance(bundle[k], str))
                    for k in ("active_prompt", "staged_transcript_path"))
            and "watermark" in bundle and valid_watermark(bundle["watermark"])
            and isinstance(turns, list)
            and all(isinstance(turn, dict) and isinstance(turn.get("role"), str)
                    and isinstance(turn.get("text"), str) for turn in turns)
            and ("last_final_answer_index" not in bundle
                 or (u64(bundle["last_final_answer_index"]) and bundle["last_final_answer_index"] < len(turns)))
            and ("background_note" not in bundle or isinstance(bundle["background_note"], str)))


def same(left, right):
    # In Python True == 1. JSON equality here also checks nested value types.
    return json.dumps(left, sort_keys=True) == json.dumps(right, sort_keys=True)


@dataclass
class Rotation:
    """Reconstruct the protocol without trusting the claimed post-state."""

    step: int = 0
    phase: str = "running"
    epoch: int = 0
    active: dict | None = None
    pending: dict | None = None
    handoff: dict | None = None
    typed: bool = False
    tried: list[str] = field(default_factory=list)
    queued: dict[str, dict] = field(default_factory=dict)
    last_token: int = 0

    def require(self, condition, detail, rule="TypeOK"):
        if not condition:
            raise TraceViolation(self.step, rule, detail)

    def check(self, row):
        self.step += 1
        required = {"step", "phase_before", "phase_after", "swap_epoch", "active_before",
                    "active_lease", "pending_lease", "replacement_typed", "queued_count",
                    "queued", "input", "effects"}
        self.require(isinstance(row, dict) and row.keys() == required,
                     "expected a complete RotationObservation with effects")
        self.require(u64(row["step"]) and row["step"] == self.step,
                     "steps must start at 1 with no gaps or repeats", "TraceComplete")
        self.require(row["phase_before"] == self.phase, f"expected start in {self.phase}", "Next")
        self.require(u64(row["swap_epoch"]) and u64(row["queued_count"])
                     and type(row["replacement_typed"]) is bool
                     and all(row[key] is None or u64(row[key])
                             for key in ("active_lease", "pending_lease")), "invalid state values")
        if self.step == 1:
            self.active = row["active_before"]
            self.require(self.active is None or valid_lease(self.active), "bad initial lease")
            self.last_token = token(self.active) or 0
        self.require(same(row["active_before"], self.active), "wrong serving lease", "ActiveLease")
        effects = row["effects"]
        self.require(isinstance(effects, list) and all(isinstance(e, dict) for e in effects),
                     "effects must be an array of records")
        event = row["input"]
        self.require(isinstance(event, dict) and isinstance(event.get("action"), str), "bad input")
        action = event["action"]
        if action != "user_queued_prompt":
            self.require(u64(event.get("now_secs")), "bad time")
        if action in ("limit_detected", "no_account_available", "replacement_limited"):
            self.require(isinstance(event.get("reason"), str), "missing reason")
        if action == "limit_detected":
            self.require("watermark" in event and valid_watermark(event["watermark"]), "bad transcript watermark")

        if action == "original_check_result" and (
            event.get("transcript_advanced") or event.get("quota_renewed") or not event.get("still_limited")
        ):
            self.require(not any(e.get("effect") in ("release_lease", "commit_in_place_swap")
                                 for e in effects), "original must keep serving", "NoStaleOriginalStop")
        expected = self.advance(action, event)
        self.require(len(effects) == len(expected), "wrong effect count", "Effects")
        for (rule, wanted), actual in zip(expected, effects):
            # Message wording is a UI choice. The type, order, status and all
            # lease, handoff and prompt payloads are part of the protocol.
            actual = dict(actual)
            text_field = {"emit_osc7501": "message", "show_inline_notice": "text",
                          "commit_in_place_swap": "banner"}.get(wanted["effect"])
            if text_field:
                self.require(isinstance(actual.pop(text_field, None), str),
                             f"missing {text_field}", rule)
            self.require(same(actual, wanted), f"expected {wanted['effect']} and its payload", rule)

        self.require(row["phase_after"] == self.phase, f"expected end in {self.phase}", "Next")
        self.require(row["swap_epoch"] == self.epoch, "wrong epoch", "MonotonicSwapEpoch")
        self.require(row["active_lease"] == token(self.active)
                     and row["pending_lease"] == token(self.pending), "wrong lease", "ActiveLease")
        self.require(row["replacement_typed"] == self.typed, "lost typing", "KeepTypedReplacement")
        self.require(row["queued_count"] == len(self.queued)
                     and same(row["queued"], list(self.queued.values())),
                     "wrong queue contents or order", "NoLostQueuedPrompts")

    def advance(self, action, event):
        working = ("Effects", {"effect": "emit_osc7501", "status": "working"})
        notice = ("Effects", {"effect": "show_inline_notice"})
        if action == "user_queued_prompt":
            prompt = event.get("prompt")
            self.require(isinstance(prompt, dict) and isinstance(prompt.get("id"), str)
                         and prompt["id"] and isinstance(prompt.get("text"), str)
                         and type(prompt.get("has_images")) is bool and u64(prompt.get("queued_at_secs")),
                         "invalid queued prompt")
            self.queued.setdefault(prompt["id"], prompt)
            return []
        if action == "limit_detected" and self.phase == "running":
            self.phase = "looking_for_account"
            self.tried = [self.active["account_id"]] if self.active else []
            return [working, self.request()]
        if self.phase == "looking_for_account":
            if action == "no_account_available":
                self.phase = "running"
                self.tried.clear()
                return [("Effects", {"effect": "emit_osc7501", "status": "blocked"}), notice]
            if action == "replacement_leased":
                lease, handoff = event.get("lease"), event.get("handoff")
                self.require(valid_lease(lease) and isinstance(handoff, dict), "bad grant")
                self.require(lease["token"] > self.last_token and lease["account_id"] not in self.tried,
                             "stale token or excluded account", "FreshReplacement")
                self.require(isinstance(handoff.get("handoff_id"), str) and handoff["handoff_id"]
                             and valid_handoff_payload(handoff)
                             and handoff.get("session_id") == lease["session_id"]
                             and handoff.get("target_account") == lease["account_id"]
                             and handoff.get("target_provider") == lease["provider"]
                             and handoff.get("source_provider") in PROVIDERS
                             and isinstance(handoff.get("source_account"), str) and handoff["source_account"]
                             and (not self.active or
                                  (self.active["session_id"] == lease["session_id"]
                                   and self.active["host_id"] == lease["host_id"]
                                   and handoff["source_provider"] == self.active["provider"]
                                   and handoff["source_account"] == self.active["account_id"])),
                             "wrong handoff", "StageReplacement")
                self.last_token = lease["token"]
                self.tried.append(lease["account_id"])
                self.phase = "awaiting_admission"
                self.pending, self.handoff = lease, handoff
                return [("StageReplacement", {"effect": "stage_and_spawn_replacement",
                                              "lease": lease, "handoff": handoff})]
        if self.pending is not None:
            if action == "replacement_user_typed":
                self.typed = True
                return []
            if action in ("replacement_limited", "replacement_timed_out"):
                self.phase = "looking_for_account"
                return [self.cleanup(), self.request()]
            if action == "replacement_admitted" and self.phase == "awaiting_admission":
                self.phase = "confirming_original"
                return [("NoStaleOriginalStop", {"effect": "check_original_before_stop"})]
            if action == "original_check_result" and self.phase == "confirming_original":
                self.require(all(type(event.get(k)) is bool for k in
                                 ("still_limited", "transcript_advanced", "quota_renewed")),
                             "missing original check flags")
                self.phase = "running"
                self.tried.clear()
                if not event["still_limited"] or event["transcript_advanced"] or event["quota_renewed"]:
                    return [self.cleanup(), working, notice]
                return self.commit(event["now_secs"]) + [working]
        raise TraceViolation(self.step, "Next", f"unexpected {action} in {self.phase}")

    def request(self):
        return "ExcludeTried", {"effect": "request_replacement_lease", "exclude": self.tried}

    def cleanup(self):
        if self.typed:
            effect = {"effect": "release_typed_replacement", "lease_token": token(self.pending)}
        else:
            effect = {"effect": "retire_untyped_replacement", "lease_token": token(self.pending),
                      "discard_handoff_id": self.handoff["handoff_id"]}
        self.typed = False
        self.handoff = self.pending = None
        return "KeepTypedReplacement", effect

    def commit(self, now):
        effects = []
        if self.active:
            effects.append(("NoStaleOriginalStop", {"effect": "release_lease",
                                                    "lease_token": token(self.active)}))
        self.active, self.pending = self.pending, None
        self.epoch += 1
        self.typed = False
        prompts = list(self.queued.values())
        if self.handoff["continuation_prompt"]:
            prompts.insert(0, {"id": "continuation:" + self.handoff["handoff_id"],
                               "text": self.handoff["continuation_prompt"],
                               "has_images": False, "queued_at_secs": now})
        self.handoff = None
        self.queued.clear()
        effects.append(("CommitInPlaceSwap", {"effect": "commit_in_place_swap",
                                             "new_epoch": self.epoch, "new_lease": self.active,
                                             "deliver_prompts": prompts}))
        return effects


def validate_events(events, expected_steps):
    state = Rotation()
    for row in events:
        state.check(row)
    if not state.step or not u64(expected_steps) or state.step != expected_steps:
        raise TraceViolation(state.step + 1, "TraceComplete",
                             f"read {state.step} steps, expected {expected_steps}. "
                             "Supply --expected-steps from the producer.")
    return state.step


def unique_fields(pairs):
    record = dict(pairs)
    if len(record) != len(pairs):
        raise ValueError("duplicate JSON field")
    return record


def validate_file(path, expected_steps):
    events = []
    with path.open("r", encoding="utf-8") as fh:
        for line_no, raw in enumerate(fh, start=1):
            try:
                events.append(json.loads(raw.strip(), object_pairs_hook=unique_fields))
            except ValueError as exc:
                raise TraceViolation(f"line {line_no}", "TypeOK", f"invalid JSON: {exc}") from exc
    if events and isinstance(events[0], dict) and events[0].get("trace") == "mission-actor":
        if expected_steps is not None:
            raise TraceViolation(1, "TypeOK", "expected rotation observations")
        try:
            return mission_trace.validate_events(events)
        except mission_trace.Violation as exc:
            raise TraceViolation(exc.step, exc.invariant, exc.detail) from exc
    return validate_events(events, expected_steps)


def _dummy_lease(token: int) -> dict[str, Any]:
    return {
        "token": token,
        "session_id": "s1",
        "host_id": "h1",
        "account_id": f"acct-{token}",
        "provider": "claude",
        "tier": "frontier",
        "acquired_at_secs": 100,
        "expires_at_secs": 400,
    }


def _dummy_handoff() -> dict[str, Any]:
    return {
        "handoff_id": "ho-1",
        "session_id": "s1",
        "cwd": "/tmp",
        "source_provider": "claude",
        "source_account": "acct-1",
        "target_provider": "claude",
        "target_account": "acct-2",
        "active_prompt": None,
        "recent_turns": [],
        "redacted_screen_tail": "",
        "staged_transcript_path": None,
        "watermark": None,
        "continuation_prompt": "continue",
    }


def _dummy_prompt(pid: str) -> dict[str, Any]:
    return {"id": pid, "text": "hello", "has_images": False, "queued_at_secs": 105}


def _run_self_test():
    initial, new = _dummy_lease(1), _dummy_lease(2)
    handoff, prompt = _dummy_handoff(), _dummy_prompt("p1")
    working = {"effect": "emit_osc7501", "status": "working", "message": "working"}

    def row(step, before, after, action, effects, *, pending=None, typed=False,
            active=1, epoch=0, queued=None, **data):
        queued = [prompt] if queued is None else queued
        if action != "user_queued_prompt":
            data["now_secs"] = 110
        return dict(step=step, phase_before=before, phase_after=after, swap_epoch=epoch,
                    active_before=initial, active_lease=active, pending_lease=pending,
                    queued_count=len(queued), queued=queued, replacement_typed=typed,
                    effects=effects, input=dict(action=action, **data))

    running, looking = "running", "looking_for_account"
    waiting, confirming = "awaiting_admission", "confirming_original"
    prefix = [
        row(1, running, looking, "limit_detected", [
            working, {"effect": "request_replacement_lease", "exclude": ["acct-1"]}],
            reason="limit", watermark=None, queued=[]),
        row(2, looking, looking, "user_queued_prompt", [], prompt=prompt),
        row(3, looking, waiting, "replacement_leased", [
            {"effect": "stage_and_spawn_replacement", "lease": new, "handoff": handoff}],
            pending=2, lease=new, handoff=handoff),
        row(4, waiting, confirming, "replacement_admitted", [
            {"effect": "check_original_before_stop"}], pending=2),
    ]
    continuation = {"id": "continuation:ho-1", "text": "continue",
                    "has_images": False, "queued_at_secs": 110}
    commit = prefix + [
        row(5, confirming, running, "original_check_result", [
            {"effect": "release_lease", "lease_token": 1},
            {"effect": "commit_in_place_swap", "new_epoch": 1, "new_lease": new,
             "banner": "swapped", "deliver_prompts": [continuation, prompt]}, working],
            active=2, epoch=1, queued=[], still_limited=True, transcript_advanced=False, quota_renewed=False)
    ]
    withdraw = prefix + [
        row(5, confirming, confirming, "replacement_user_typed", [], pending=2, typed=True),
        row(6, confirming, running, "original_check_result", [
            {"effect": "release_typed_replacement", "lease_token": 2},
            working, {"effect": "show_inline_notice", "text": "withdrawn"}],
            still_limited=True, transcript_advanced=True, quota_renewed=False)
    ]
    validate_events(commit, 5)
    validate_events(withdraw, 6)

    def reject(rows, count, step, invariant):
        try:
            validate_events(rows, count)
        except TraceViolation as exc:
            if (exc.step, exc.invariant) == (step, invariant):
                return
            raise
        raise AssertionError(f"accepted bad {invariant} at {step}")

    reject([], 0, 1, "TraceComplete")
    reject(commit[:-1], 5, 5, "TraceComplete")
    reject(commit[1:], 5, 1, "TraceComplete")
    reject(commit, None, 6, "TraceComplete")
    controls = [
        (commit, 1, "phase_before", "unknown", "Next"),
        (commit, 1, "input", dict(commit[0]["input"], watermark=True), "TypeOK"),
        (commit, 1, "input", dict(commit[0]["input"], watermark={"path": "log", "inode": 1}), "TypeOK"),
        (commit, 2, "step", 1, "TraceComplete"),
        (commit, 3, "effects", [], "Effects"),
        (commit, 4, "queued_count", 0, "NoLostQueuedPrompts"),
        (commit, 5, "swap_epoch", 0, "MonotonicSwapEpoch"),
        (commit, 5, "active_lease", 1, "ActiveLease"),
        (commit, 5, "input", dict(commit[-1]["input"], transcript_advanced=True),
         "NoStaleOriginalStop"),
        (withdraw, 5, "replacement_typed", False, "KeepTypedReplacement"),
        (withdraw, 6, "effects", [{"effect": "retire_untyped_replacement", "lease_token": 2,
                                   "discard_handoff_id": "ho-1"}, *withdraw[-1]["effects"][1:]],
         "KeepTypedReplacement"),
    ]
    for rows, step, key, value, rule in controls:
        bad = deepcopy(rows)
        bad[step - 1][key] = value
        reject(bad, len(rows), step, rule)

    # An invalid bundle can appear intact on both sides of the transition.
    mark = {"path": "log", "inode": 7, "byte_len": 42}
    full = deepcopy(commit)
    full[0]["input"]["watermark"] = mark
    bundle = dict(handoff, watermark=mark, active_prompt="resume", staged_transcript_path="log",
                  recent_turns=[{"role": "assistant", "text": "done"}], last_final_answer_index=0,
                  background_note="check the result")
    full[2]["input"]["handoff"] = full[2]["effects"][0]["handoff"] = bundle
    validate_events(full, len(full))
    malformed = [
        {k: v for k, v in bundle.items() if k != "cwd"},
        dict(bundle, recent_turns=True),
        dict(bundle, recent_turns=[{"role": "assistant", "text": 0}]),
        dict(bundle, last_final_answer_index=True),
        dict(bundle, last_final_answer_index=1),
        dict(bundle, watermark=dict(mark, inode=False)),
        dict(bundle, watermark=dict(mark, byte_len=-1)),
        dict(bundle, active_prompt=[]),
        dict(bundle, redacted_screen_tail=None),
        dict(bundle, background_note=0),
    ]
    for invalid in malformed:
        bad = deepcopy(full)
        bad[2]["input"]["handoff"] = bad[2]["effects"][0]["handoff"] = invalid
        reject(bad, len(bad), 3, "StageReplacement")
    print(f"Rotation observations passed 3 histories and {len(controls) + len(malformed) + 4} fault checks")
    print(f"Mission traces passed {mission_trace.self_test()} checks")


def _is_mission_trace(path: Path) -> bool:
    with path.open("r", encoding="utf-8") as fh:
        first = fh.readline()
    try:
        return json.loads(first).get("trace") == "mission-actor"
    except (json.JSONDecodeError, AttributeError):
        return False


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Validate complete rotation observations or mission histories."
    )
    parser.add_argument(
        "trace_files",
        nargs="*",
        type=Path,
        help="Paths to JSONL files, each validated on its own",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in positive and negative invariant tests",
    )
    parser.add_argument("--expected-steps", type=int, action="append",
                        help="one independent event count per file when checking rotations")
    args = parser.parse_args(argv)

    if args.self_test:
        try:
            _run_self_test()
        except Exception as exc:
            print(f"SELF-TEST FAILED: {exc}", file=sys.stderr)
            return 1
        return 0

    if not args.trace_files:
        parser.error("provide a trace_file path or --self-test")

    # One interpreter checks every file, so a caller with many traces pays for one
    # start. Each file starts from a fresh state and fails on its own.
    counts = args.expected_steps or [None] * len(args.trace_files)
    if len(counts) != len(args.trace_files):
        parser.error("supply one expected count per rotation file")
    status = 0
    for trace_file, expected in zip(args.trace_files, counts):
        try:
            n = validate_file(trace_file, expected)
        except TraceViolation as exc:
            print(f"TRACE VALIDATION FAILED: {trace_file}: {exc}", file=sys.stderr)
            status = max(status, 1)
            continue
        except OSError as exc:
            print(f"ERROR reading {trace_file}: {exc}", file=sys.stderr)
            status = 2
            continue
        model = "the mission actor models" if _is_mission_trace(trace_file) else "the rotation observation contract"
        print(f"OK: {trace_file} ({n} steps validated against {model})")
    return status


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
