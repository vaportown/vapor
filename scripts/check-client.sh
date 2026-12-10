#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# The unpublished follower's virtual-time tests and a real isolated daemon run
# outside the shipping workspace timer. Only execution counts towards its gate.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"
target="${CARGO_TARGET_DIR:-target}/debug"
cargo test --locked -p vapor-client --doc --quiet
cargo test --locked -p vapor-client --all-targets --no-run --quiet
cargo build --locked -p vapord --bin vapord --quiet
cargo build --locked -p vapor-client --example event_conformance --quiet
start="$(python3 -c 'import time; print(time.monotonic_ns())')"
cargo test --locked -p vapor-client --all-targets --quiet
"$target/examples/event_conformance" "$target/vapord"
python3 - "$ROOT_DIR/budgets.json" "$start" <<'PY'
import json, sys, time

elapsed = (time.monotonic_ns() - int(sys.argv[2])) // 1_000_000
with open(sys.argv[1]) as source:
    spec = json.load(source)["budgets"]["client_tests_ms"]
assert spec["runner"] == "linux-client" and spec["crate"] == "vapor-client"
print(f"Event follower tests and real-daemon conformance: {elapsed} ms (Linux limit {spec['max']} ms)")
if sys.platform.startswith("linux") and elapsed > spec["max"]:
    sys.exit("BUDGET CHECK FAILED: client_tests_ms exceeded its maximum")
PY
