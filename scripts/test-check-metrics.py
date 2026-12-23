#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""A missing or duplicate screen timing must fail even when the test exits zero."""
import json
from pathlib import Path
import runpy

check = runpy.run_path(str(Path(__file__).with_name("check-metrics.py")))["check"]
first = "home_first_frame_ms_p95"
key = "home_key_to_frame_ms_p95"
limits = json.loads((Path(__file__).resolve().parents[1] / "budgets.json").read_text())["budgets"]
frame = f"test time_the_first_frame_and_each_key ... PERF_METRIC {first}=50.00"
press = f"PERF_METRIC {key}=8.00"
assert not check([frame, press], limits, [first, key])
for lines in ([], [frame], [press], [frame, frame, press], [frame, press, press],
              [frame + "1", press], [frame, press + "1"]):
    assert check(lines, limits, [first, key]), lines
for invalid in ("NaN", "inf", "-1", "", "8 ms"):
    assert check([frame, f"PERF_METRIC {key}={invalid}"], limits, [first, key])
speed = {"rate": {"min": 10, "unit": "MB/s"}}
assert not check(["PERF_METRIC rate=10"], speed, ["rate"])
assert check(["PERF_METRIC rate=9.9"], speed, ["rate"])
