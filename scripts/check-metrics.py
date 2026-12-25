#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check each requested measurement once, even if Cargo ran zero tests."""
import json
import math
from pathlib import Path
import sys


def check(lines, limits, names):
    pending = set(names)
    errors = []
    for line in lines:
        # With one test thread, libtest can print the test name on the same line.
        _, marker, metric = line.partition("PERF_METRIC ")
        if not marker:
            continue
        name, _, raw = metric.strip().partition("=")
        if name not in names:
            continue
        if name not in pending:
            errors.append(f"Duplicate measurement for {name}.")
            continue
        pending.remove(name)
        spec = limits[name]
        try:
            value = float(raw)
        except ValueError:
            value = math.nan
        if ("max" in spec) == ("min" in spec):
            errors.append(f"Set one minimum or maximum for {name}.")
        elif not math.isfinite(value) or value < 0:
            errors.append(f"Invalid measurement for {name}: {raw!r}.")
        elif "max" in spec and value > spec["max"]:
            errors.append(f"{name} measured {value} {spec['unit']}, above the limit of {spec['max']} {spec['unit']}.")
        elif "min" in spec and value < spec["min"]:
            errors.append(f"{name} measured {value} {spec['unit']}, below the minimum of {spec['min']} {spec['unit']}.")
    return errors + [f"Missing measurement for {name}." for name in sorted(pending)]


if __name__ == "__main__":
    limits = json.loads(Path(__file__).resolve().parents[1].joinpath("budgets.json").read_text())["budgets"]
    names = sys.argv[1:]
    if not names:
        sys.exit("Name the measurements to check.")
    lines = sys.stdin.readlines()
    sys.stdout.writelines(lines)
    errors = check(lines, limits, names)
    if errors:
        sys.exit("\n".join(errors))
