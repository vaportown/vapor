#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Run every registered Blood test and replay named faults in private copies."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

POLICY = Path(__file__).resolve().parents[1] / "blood" / "policy"
# Each fault must produce a failing tape for one named test, and that
# exact tape must pass against the unmodified package.
FAULTS = (
    ("[sessions.reopen] replay a replaced result before confirmation", "session_path.blood",
     "!ready || !current || answer", "!ready || (current && !current) || answer"),
    ("[sessions.open] replay an interrupted session after the final answer", "session_path.blood",
     "if answer { return 2 }", "if answer && !interrupted { return 2 }"),
    ("[screen.guard] replay a browser response for a dismissed address", "browser.blood",
     "phase != 1 || number != waiting", "phase != 1 || number < waiting"),
    ("[screen.guard] replay a second open after the browser failed", "browser.blood",
     "phase == 0 && waiting == 0", "phase != 1 && waiting == 0"),
    ("[sessions.open] replay a lost queue receipt followed by a claim", "reply_watch.blood",
     "next = if queued { 3u8 }", "next = if queued { 4u8 }"),
    ("[sessions.open] replay a delayed claim without extending its deadline", "reply_watch.blood",
     "if keep && elapsed >= 75000", "if keep && elapsed > 75000"),
    ("[screen.guard] replay a retired visit before a live one", "visits.blood",
     "let steps = 1u16", "let steps = if (mask & 1u16) == 0 { 0u16 } else { 1u16 }"),
    ("[screen.guard] replay back during review", "visits.blood",
     "if flags != 3", "if flags != 3 && flags != 7"),
    ("[limit.safe] replay the prefix of a busy report", "replacement.blood",
     "(flags & 31u8) != 31", "(flags & 23u8) != 23"),
    ("[limit.safe] replay an editor that just appeared", "replacement.blood",
     "else { 20u64 }", "else { 1u64 }"),
    ("[settings.first-run] replay a sign-in starting the service", "setup.blood",
     "if inspected && install && !starting", "if inspected && install && (!starting || login)"),
    ("[settings.first-run] replay a review during a reconnect", "setup.blood",
     "if settings && (choices & 2u8) != 0", "if settings && !rex && (choices & 2u8) != 0"),
    ("[queue.person-answers] replay an approval with no refusal", "permission.blood",
     "(seen & 3u32) != 3", "(seen & 1u32) != 1"),
    ("[queue.person-answers] replay a repeated permission", "permission.blood",
     "if (seen & bit) != 0", "if (seen & bit) == 99"),
    ("replay a price wrapped under a menu choice", "limits.blood",
     "if opened { 2u8 }", "if opened { 1u8 }"),
    ("replay a local tracking restriction", "limits.blood",
     "if (facts & 16u8) != 0", "if (facts & 16u8) == 0"),
    ("replay an enabled install before the notice", "limits.blood",
     "if (facts & 4u8) == 0 { return 5 }", "if (facts & 4u8) != 0 { return 5 }"),
    ("replay the exact rollout cutoff", "limits.blood",
     "bucket >= percent", "bucket > percent"),
    ("replay a blocked emergency release", "limits.blood",
     "if (facts & 4u8) != 0 { return 3 }", "if (facts & 4u8) == 0 { return 3 }"),
    ("[usage.actions] replay a sign-in during a shared switch", "recovery.blood",
     "if slot == 4 { 1u8 }", "if slot == 4 { 3u8 }"),
    ("[usage.actions] replay a reset for a signed-out login", "recovery.blood",
     "if credit && state != 2", "if credit && state != 3"),
    ("replay a fork followed by a foreign answer and a total", "recording.blood",
     "if facts == 3 { return state", "if facts == 2 { return state"),
    ("replay every input token coming from the cache", "recording.blood",
     "n[2] > n[0] - n[1]", "n[2] >= n[0] - n[1]"),
    ("replay a repeated final answer and a real start", "recording.blood",
     "if start || (replied", "if !start || (replied"),
    ("replay a skipped event after a full page", "events.blood",
     "if rows.len() == limit && cursor[0] != last", "if rows.len() > limit && cursor[0] != last"),
    ("replay a stalled page after host filtering", "events.blood",
     "if after < head && cursor[0] == after", "if after < head && cursor[0] < after"),
    ("[settings.now] replay a single change without reaffirming its neighbors", "switches.blood",
     "if setup || pick != 0", "if !setup || pick != 0"),
    ("replay a retained row inside an event gap", "events.blood",
     "if row <= last || row > head", "if row < last || row > head"),
    ("[screen.guard] replay a withdrawn reference during review", "reference.blood",
     "if (flags & 2u8) != 0", "if (flags & 1u8) != 0"),
    ("[sessions.search] replay a search crossing a group boundary", "context.blood",
     "(facts & 1u8) == 0", "(facts & 1u8) == 1"),
    ("[field.project] replay one stale target in a valid batch", "reservations.blood",
     "if (row & 8u8) == 0 { return 3 }", "if (row & 8u8) == 0 { return 0 }"),
    ("[screen.select] replay a heading after Unicode and line breaks", "typeset.blood",
     "start | (end << 24)", "(start + 1) | (end << 24)"),
    ("[queue.answer-once] replay a late result after a lost connection", "delivery.blood",
     "if phase >= 3", "if phase > 3"),
    ("[missions.wait] replay a pulse held through cooldown", "mission_watch.blood",
     "if now < allowed", "if now <= allowed"),
    ("[queue.answer-once] replay a changed choice before confirmation", "answers.blood",
     "let ready = read && valid", "let ready = valid"),
    ("[screen.guard] replay a toolbar during a reply", "navigation.blood",
     "mode != 1 || page > 7", "(mode & 1u8) == 0 || page > 7"),
    ("[screen.widths] replay a growing prompt", "desktop.blood",
     "sizes[9] = size(168, zoom)", "sizes[9] = sizes[8]"),
    ("[screen.widths] replay a sidebar collapse", "navigation.blood",
     "if reader && (flags & 32u8)", "if split && (flags & 32u8)"),
    ("[missions.stop] replay a report due at the same time as a poll", "schedule.blood",
     "timed && now >= report", "timed && now > report"),
    ("[screen.guard] presented boundary", "policy.blood", "at - first >= 400u64", "at - first > 400u64"),
    ("[screen.guard] replay interrupted restart", "turn.blood", "if flags != 1 { return CHECKPOINT }",
     "if (flags & 1u8) == 0 { return CHECKPOINT }"),
    ("[screen.guard] replay hidden paint", "turn.blood", "if yes { RECEIPT } else { PUBLISH }", "RECEIPT"),
    ("[screen.guard] replay skipped disclosure", "navigation.blood", "top <= seen && bottom > seen", "bottom > seen"),
    ("[queue.changed] replay a stale answer", "notice.blood", "versioned && arg != updated",
     "versioned && arg == updated"),
)
TAPES = {"vaporpolicy." + title for title, *_ in FAULTS}
TESTS = {
    *TAPES,
    "vaporpolicy.[sessions.reopen] opening a reader never sends a request",
    "vaporpolicy.[screen.guard] only a new address review can open a browser",
    "vaporpolicy.[sessions.open] any pending reply can be read without sending it",
    "vaporpolicy.[screen.guard] the nearest available reader in each direction",
    "vaporpolicy.[queue.person-answers] one refusal and a visible duration",
    "vaporpolicy.[limit.safe] a replacement needs an uninterrupted empty frame",
    "vaporpolicy.a menu is the last block with a pointer or a hint",
    "vaporpolicy.only complete consent can enable a report",
    "vaporpolicy.a block takes priority over a critical update",
    "vaporpolicy.[usage.actions] review and recovery keep the terminal order",
    "vaporpolicy.each Codex answer belongs to its thread and tier",
    "vaporpolicy.invalid token counts are rejected without changing any bucket",
    "vaporpolicy.recent activity retires stale replies and keeps repeated final answers",
    "vaporpolicy.[settings.first-run] only setup includes an untouched switch",
    "vaporpolicy.[settings.first-run] one step even when observations overlap",
    "vaporpolicy.event cursors follow a retained prefix and a filtered suffix",
    "vaporpolicy.event retention is monotone and bounded even at the last position",
    "vaporpolicy.[screen.guard] only an ordinary reading surface can start a reference",
    "vaporpolicy.[sessions.search] only neighboring statuses in an unranked list get a divider",
    "vaporpolicy.[sessions.search] equal folder names keep the first different component",
    "vaporpolicy.[queue.answer-once] only the right receipt can confirm a launch or answer",
    "vaporpolicy.[queue.person-answers] every selection needs a separate read and confirmation",
    "vaporpolicy.[field.project] production renewal and release match every reservation edge",
    "vaporpolicy.[field.project] admission and release distinguish named writers and local people",
    "vaporpolicy.[screen.select] a table stays aligned and a transcript cannot make links",
    "vaporpolicy.[screen.select] code and emphasis use source ranges and ignore markup in fences",
    "vaporpolicy.[field.project] competing writes have one commit point and the last read sees it",
    "vaporpolicy.[field.project] both paths cover every revision and expiry",
    "vaporpolicy.[missions.wait] a gap cannot prove absence or continuous readiness",
    "vaporpolicy.[missions.wait] a held edge fires once when the cooldown ends",
    "vaporpolicy.[screen.widths] the toolbar offers only routes Home can display",
    "vaporpolicy.[screen.widths] every layout has a way to read or select work",
    "vaporpolicy.[missions.wait] only an active wait can be polled before its deadline",
    "vaporpolicy.[usage.forecast] a nearby reset takes priority over a steady estimate",
    "vaporpolicy.[sessions.search] a section keeps ranking and counts across filters",
    "vaporpolicy.[sessions.search] a key and a background update recover a missing row differently",
    "vaporpolicy.[queue.changed] every notification edge matches the inbox model",
    "vaporpolicy.[queue.answer-once] a later action cannot reopen the first resolution",
    "vaporpolicy.the first timer wins and expiry takes precedence over a reminder",
    "vaporpolicy.[screen.guard] real disclosure and control checks follow every reader edge",
    "vaporpolicy.[screen.guard] only steady views can extend the uninterrupted review",
    "vaporpolicy.[screen.select] an interrupted paste starts a separate undo step",
    "vaporpolicy.[screen.fast] equal rows write nothing and changed graphemes redraw their tails",
    "vaporpolicy.[screen.guard] the event loop publishes only after effects settle",
    "vaporpolicy.[screen.guard] a pending paste blocks restart at every boundary",
    "vaporpolicy.[screen.tap] only a printed link can be followed",
    "vaporpolicy.[sessions.open] queueing never implies steering or a new session",
    "vaporpolicy.[screen.guard] navigation never promotes an answer or a draft on its own",
    "vaporpolicy.[screen.guard] a control belongs to its displayed version and active host",
    "vaporpolicy.overview keeps usage and active missions above long pending questions",
    "vaporpolicy.reader keeps prose proportional and reserves fixed width for code and paths",
    "vaporpolicy.replace a reversed selection without splitting emoji or an accent",
    "vaporpolicy.density preserves text size and zoom protects the reader width",
    "vaporpolicy.search ranks the current chapter above the summary and initials below both",
    "vaporpolicy.search preserves each matched Unicode scalar and refuses incomplete marks",
    "vaporpolicy.[screen.guard] pending rows and backward time cannot arm a click",
    "vaporpolicy.[shepherd.disk] both sides of the watch threshold must be exercised",
    "vaporpolicy.[shepherd.disk] watch comparisons across 64 bit samples",
    "vaporpolicy.[shepherd.disk] watch port conforms on every model edge, and loses its streak on gaps",
    "vaporpolicy.a bounded exploration cannot pass for full conformance",
    "vaporpolicy.a feed checkpoint must tie its cursor and rows together",
    "vaporpolicy.a lost answer can commit or be absent while conflicting successes cannot both commit",
    "vaporpolicy.one logical review stays safe and reconciles if lookup eventually answers",
    "vaporpolicy.refuse an early click, an old review and a reset after a lost reply",
}
DISK = "vaporpolicy.a feed checkpoint must tie its cursor and rows together"
SURFACES = {
    "surfaces.[screen.guard] a handoff retires the previous surface and keeps one selection",
    "surfaces.[sessions.search] both renderers hit the first remaining session after filtering",
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def check_report(data, expected):
    """A cache hit, listing, refusal or partial evaluation cannot certify a build."""
    require(data["ok"] and data["exit_code"] == 0 and not data["listing"], "no passing run")
    for key in ("refused", "failed", "cached", "omitted", "skipped"):
        require(data[key] == 0, "unexpected " + key)
    require(not data["refusals"], "refused suite")
    require(data["head"] and data["head"] == data["evaluated"], "stale evaluation")
    require({row["name"] for row in data["choices"]} == expected, "test registry mismatch")
    require(data["passed"] == data["executed"] == data["picked"] == len(data["choices"]) == len(expected) > 0,
            "unexpected test count")
    for row in data["choices"]:
        obs = row["observation"]
        require(obs and obs["stop"] == "Complete" and obs["ran"] > 0 and not row["cached"],
                "unverified " + row["name"])


def run(*args, cwd=POLICY, code=0):
    cmd = [os.environ.get("BLOOD", "blood"), "--frozen", "--json", *args]
    env = dict(os.environ, BLOOD_OFFLINE="1", BLOOD_TOOLCHAIN_AUTO="0", BLOOD_NO_VERDICT_CACHE="1")
    if cwd != POLICY:
        # Each mutated source tree has a unique compiler cache key. Drop
        # that cache with its fixture after replay, including on failure.
        env["XDG_CACHE_HOME"] = str(cwd.parent / "cache")
    result = subprocess.run(cmd, cwd=cwd, text=True, stdout=subprocess.PIPE, env=env, timeout=600)
    require(result.returncode == code, f"{args} exited {result.returncode}\n{result.stdout[-4000:]}")
    return result.stdout


def test(*args, **kwargs):
    return json.loads(run("test", *args, **kwargs))


def suite(expected, *args):
    data = test(*args)
    check_report(data, expected)
    print(f"{' '.join(args)} passed {len(expected)} tests", flush=True)
    return data


def fault(path, name, *args):
    data = test("--engine", "vm", *args, cwd=path, code=1)
    require(data["failed"] == data["executed"] == len(data["choices"]) == 1
            and not data["refused"] and data["choices"][0]["name"] == name, "wrong fault for " + name)
    obs = data["choices"][0]["observation"]
    require(obs["stop"] == "Failed" and obs["detail"] in {
        "assertion_failed: false != true", "assertion_failed: true != false",
    }, f"expected failed assertion in {name}, got {obs}")
    return obs


def exercise_faults(directory):
    for index, (title, filename, before, after) in enumerate(FAULTS):
        name = "vaporpolicy." + title
        with tempfile.TemporaryDirectory(dir=directory) as run_dir:
            bad = Path(run_dir) / f"broken-{index}"
            shutil.copytree(POLICY.parent, bad)
            src = bad / "policy" / filename
            text = src.read_text()
            require(text.count(before) == 1, "apply fault exactly once for " + name)
            src.write_text(text.replace(before, after))
            obs = fault(bad, name, "-k", title, "--fuzz", "128")
            token = obs["reduced"] or obs["original"]
            require(token.startswith("bt1_") and name in token, "missing replay for " + name)
            require(fault(bad, name, "--replay", token)["original"] == token, "wrong replay for " + name)
        repaired = suite({name}, "--engine", "vm", "--replay", token)
        require(repaired["choices"][0]["observation"]["ran"] == 1, "missing repaired replay for " + name)

    denied = directory / "denied"
    shutil.copytree(POLICY.parent, denied)
    manifest = denied / "policy" / "package.blood"
    manifest.write_text(manifest.read_text().replace("test_caps: [.Fs]", "test_caps: []"))
    result = test("--engine", "native", "--tag", "crash", cwd=denied, code=2)
    require(result["refused"] == 1 and not result["executed"]
            and "does not declare capability" in str(result) and ".Fs" in str(result),
            "expected a refusal before any filesystem test ran")


def main():
    run("check")
    run("lint")
    listed = test("--list")
    require(listed["listing"] and {row["name"] for row in listed["choices"]} == TESTS | SURFACES,
            "update TESTS when the suite changes")
    suite(TESTS - {DISK}, "vaporpolicy", "--engine", "vm", "--skip-tag", "crash")
    for title, *_ in FAULTS:
        name = "vaporpolicy." + title
        seeds = suite({name}, "--engine", "vm", "-k", title, "--seeds", "0:128")
        require(seeds["choices"][0]["observation"]["ran"] == 128, "missing seeds for " + name)
    for options in ([], ["--release"], ["--guard"]):
        suite(TESTS | SURFACES, "--engine", "native", *options)
    with tempfile.TemporaryDirectory() as tmp:
        exercise_faults(Path(tmp))
    print(f"Verified {len(FAULTS)} faults, their repairs, and capability refusal.")


if __name__ == "__main__":
    main()
