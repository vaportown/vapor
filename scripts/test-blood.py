#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""The CI gate must reject results that did not execute the registered tests."""
from copy import deepcopy
from pathlib import Path
import runpy

gate = runpy.run_path(str(Path(__file__).with_name("check-blood.py")))
check = gate["check_report"]
passed = {
    "ok": True, "exit_code": 0, "head": "current", "evaluated": "current", "listing": False,
    "passed": 1, "executed": 1, "picked": 1, "refusals": [], "refused": 0, "cached": 0,
    "omitted": 0, "failed": 0, "skipped": 0,
    "choices": [{"name": "sample", "observation": {"stop": "Complete", "ran": 1}, "cached": False}],
}
check(passed, {"sample"})
for change in (
    lambda d: d.update(listing=True),
    lambda d: d.update(evaluated="stale"),
    lambda d: d.update(refused=1),
    lambda d: d.update(cached=1),
    lambda d: d.update(executed=0),
    lambda d: d.update(skipped=1),
    lambda d: d["choices"].pop(),
    lambda d: d["choices"].append(d["choices"][0]),
    lambda d: d["choices"][0].update(name="different"),
    lambda d: d["choices"][0].update(cached=True),
    lambda d: d["choices"][0]["observation"].update(ran=0),
    lambda d: d["choices"][0]["observation"].update(stop="Failed"),
):
    probe = deepcopy(passed)
    change(probe)
    try:
        check(probe, {"sample"})
    except RuntimeError:
        continue
    raise AssertionError(f"Accepted incomplete evidence {probe}")
