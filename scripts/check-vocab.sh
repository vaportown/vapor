#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# The vocabulary is developed separately from the shipped programs. Its tests
# have their own warm time budget so the workspace timer measures those programs.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-vocab --doc --quiet
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-vocab --all-targets --no-run --quiet
start="$(python3 -c 'import time; print(time.monotonic_ns())')"
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-vocab --all-targets --quiet
python3 - "$ROOT_DIR/budgets.json" "$start" <<'PY'
import json, sys, time

elapsed = (time.monotonic_ns() - int(sys.argv[2])) // 1_000_000
with open(sys.argv[1]) as source:
    spec = json.load(source)["budgets"]["vocab_tests_ms"]
assert spec["runner"] == "linux-vocab" and spec["crate"] == "vapor-vocab"
print(f"Vocabulary tests: {elapsed} ms (budget {spec['max']} ms)")
if elapsed > spec["max"]:
    sys.exit("BUDGET CHECK FAILED: vocab_tests_ms exceeded its maximum")
PY
