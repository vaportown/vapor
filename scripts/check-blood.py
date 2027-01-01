#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Run every registered Blood test and replay a fault in a private copy."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

POLICY = Path(__file__).resolve().parents[1] / "blood" / "policy"
TESTS = {
    "vaporpolicy.[screen.guard] only steady views can extend the uninterrupted review",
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
    "vaporpolicy.[screen.guard] presented boundary",
    "vaporpolicy.[shepherd.disk] both sides of the watch threshold must be exercised",
    "vaporpolicy.[shepherd.disk] watch comparisons across 64 bit samples",
    "vaporpolicy.[shepherd.disk] watch port conforms on every model edge, and loses its streak on gaps",
    "vaporpolicy.a bounded exploration cannot pass for full conformance",
    "vaporpolicy.a feed checkpoint must tie its cursor and rows together",
    "vaporpolicy.a lost answer can commit or be absent while conflicting successes cannot both commit",
    "vaporpolicy.one logical review stays safe and reconciles if lookup eventually answers",
    "vaporpolicy.refuse an early click, an old review and a reset after a lost reply",
}
TAPE = "vaporpolicy.[screen.guard] presented boundary"
DISK = "vaporpolicy.a feed checkpoint must tie its cursor and rows together"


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


def fault(path, *args):
    data = test("--engine", "vm", *args, cwd=path, code=1)
    require(data["failed"] == data["executed"] == len(data["choices"]) == 1
            and not data["refused"] and data["choices"][0]["name"] == TAPE, "wrong fault")
    obs = data["choices"][0]["observation"]
    require(obs["stop"] == "Failed" and obs["detail"] == "assertion_failed: false != true",
            "expected failure at 400 ms")
    return obs


def exercise_faults(directory):
    bad = directory / "broken"
    shutil.copytree(POLICY, bad)
    src = bad / "policy.blood"
    text = src.read_text()
    before = "at - first >= 400u64"
    require(text.count(before) == 1, "apply timing fault exactly once")
    src.write_text(text.replace(before, "at - first > 400u64"))
    obs = fault(bad, "-k", "presented boundary", "--fuzz", "128")
    token = obs["reduced"] or obs["original"]
    require(token.startswith("bt1_") and "presented boundary" in token, "missing replay")
    require(fault(bad, "--replay", token)["original"] == token, "wrong replay")
    repaired = suite({TAPE}, "--engine", "vm", "--replay", token)
    require(repaired["choices"][0]["observation"]["ran"] == 1, "missing repaired replay")

    denied = directory / "denied"
    shutil.copytree(POLICY, denied)
    manifest = denied / "package.blood"
    manifest.write_text(manifest.read_text().replace("test_caps: [.Fs]", "test_caps: []"))
    result = test("--engine", "native", "--tag", "crash", cwd=denied, code=2)
    require(result["refused"] == 1 and not result["executed"]
            and "does not declare capability" in str(result) and ".Fs" in str(result),
            "expected a refusal before any filesystem test ran")


def main():
    run("check")
    run("lint")
    listed = test("--list")
    require(listed["listing"] and {row["name"] for row in listed["choices"]} == TESTS,
            "update TESTS when the suite changes")
    suite(TESTS - {DISK}, "--engine", "vm", "--skip-tag", "crash")
    seeds = suite({TAPE}, "--engine", "vm", "-k", "presented boundary", "--seeds", "0:128")
    require(seeds["choices"][0]["observation"]["ran"] == 128, "missing seeds")
    for options in ([], ["--release"], ["--guard"]):
        suite(TESTS, "--engine", "native", *options)
    with tempfile.TemporaryDirectory() as tmp:
        exercise_faults(Path(tmp))
    print("Verified the timing fault, its repair, and capability refusal.")


if __name__ == "__main__":
    main()
