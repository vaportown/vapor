#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Run the remote view's WebRTC peer and TURN input tests (crate vapor-view-peers) off
# Apple platforms, with the test-only pure-Rust crypto provider, and hold their time
# to the budget marked `"runner": "linux-peers"`. The timed workspace run excludes the
# crate, so this step has its own budget; the build is not timed.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CPU_MODEL="$( { lscpu 2>/dev/null | sed -n 's/^Model name:[[:space:]]*//p' || true; sysctl -n machdep.cpu.brand_string 2>/dev/null || true; } | head -n 1)"
echo "Runner CPU: ${CPU_MODEL:-unknown} ($(getconf _NPROCESSORS_ONLN) logical CPUs)"

# Optimize the peer simulations and test-only crypto through Cargo's test profile.
# Debug assertions and overflow checks stay enabled, and the build stays outside the timer.
export CARGO_PROFILE_TEST_OPT_LEVEL=2

TESTS=(--test peers --test turn_input)
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-view-peers "${TESTS[@]}" --no-run --quiet
START_MS="$(python3 -c 'import time; print(int(time.time()*1000))')"
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-view-peers "${TESTS[@]}" --quiet
END_MS="$(python3 -c 'import time; print(int(time.time()*1000))')"
RUN_MS=$((END_MS - START_MS))

python3 - "$ROOT_DIR/budgets.json" "$RUN_MS" <<'PY'
import json, sys

budgets = json.load(open(sys.argv[1]))["budgets"]
known = {"linux", "macos", "linux-peers", "linux-static", "linux-shadow", "linux-vocab", "linux-client", "linux-approval"}
bad = [k for k, s in budgets.items() if s.get("runner", "linux") not in known]
if bad:
    print("BUDGET CHECK FAILED: unknown runner on", ", ".join(bad), file=sys.stderr)
    sys.exit(1)
spec = budgets["view_peer_tests_ms"]
assert spec.get("runner") == "linux-peers"
actual = int(sys.argv[2])
ok = actual <= spec["max"]
print(f"View peer tests: {actual} ms (budget {spec['max']} ms) {'OK' if ok else 'FAIL'}")
if not ok:
    print(f"BUDGET CHECK FAILED: view_peer_tests_ms: {actual} ms over {spec['max']} ms", file=sys.stderr)
    sys.exit(1)
PY
