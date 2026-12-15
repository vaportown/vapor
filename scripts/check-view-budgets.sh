#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Measure the remote view transport and hold it to the budgets marked `"runner": "macos"`.
# Its WebRTC peer uses the system's crypto frameworks, so it builds and runs only on
# Apple platforms; scripts/check-budgets.sh measures everything else on Linux.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CPU_MODEL="$(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)"
echo "Runner CPU: ${CPU_MODEL:-unknown} ($(getconf _NPROCESSORS_ONLN) logical CPUs)"

PERF_OUT="$(cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-view-peers --release --test perf_budgets -- --nocapture)"
printf '%s\n' "$PERF_OUT"

python3 - "$ROOT_DIR/budgets.json" "$PERF_OUT" <<'PY'
import json, re, sys

budgets = json.load(open(sys.argv[1]))["budgets"]
measured = {m.group(1): float(m.group(2)) for m in re.finditer(r"PERF_METRIC\s+([a-z0-9_]+)=([0-9.]+)", sys.argv[2])}
failures = []
known = {"linux", "macos", "linux-peers", "linux-static", "linux-shadow", "linux-vocab", "linux-client", "linux-approval"}
for key, spec in budgets.items():
    runner = spec.get("runner", "linux")
    if runner not in known:
        failures.append(f"{key}: unknown runner {runner!r}")
        continue
    if runner != "macos":
        continue
    if key not in measured:
        failures.append(f"missing metric {key}")
        continue
    actual, unit = measured[key], spec["unit"]
    ok = actual <= spec["max"] if "max" in spec else actual >= spec["min"]
    limit = f"<= {spec['max']}" if "max" in spec else f">= {spec['min']}"
    print(f"{key}: {actual} {unit} (budget {limit} {unit}) {'OK' if ok else 'FAIL'}")
    if not ok:
        failures.append(f"{key}: {actual} {unit} violates {limit} {unit}")
if failures:
    print("BUDGET CHECK FAILED:", "; ".join(failures), file=sys.stderr)
    sys.exit(1)
PY
