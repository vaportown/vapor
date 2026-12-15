#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail

# Run from a trusted client checkout with a corresponding relay checkout.
# Install the relay's locked dependencies with npm ci --ignore-scripts first.
if [[ $# != 1 || -z ${1:-} ]]; then
    echo "Usage: bash scripts/check-sealed-flight.sh <relay checkout>" >&2
    exit 2
fi
relay="$(cd "$1" && pwd -P)"
[[ -f "$relay/tests/support/sealed-flight/worker.mjs" ]]
cd "$(dirname "$0")/.."
bash scripts/build-sealed-verifier.sh
target="${CARGO_TARGET_DIR:-target}/relay-verifier/wasm32-unknown-unknown/release"
export VAPOR_GROUP_WASM="$(cd "$target" && pwd -P)/vapor_relay_verifier.wasm"
export VAPOR_RELAY_ROOT="$relay"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
export VAPOR_GROUP_FIXTURE="$scratch/versions.json"
cargo test --locked -p vapor-store --features sealed-sync --lib sealed_group_wire_for_relay -- --nocapture |
    sed -n 's/^group-fixture //p' > "$VAPOR_GROUP_FIXTURE"
[[ -s "$VAPOR_GROUP_FIXTURE" ]]
(cd "$relay" && node --import tsx --test tests/integration/sealed-groups.wasm.ts)
case_name=sealed_files::http::flight::paired_flight
cargo test --locked -p vapor-app-core --no-default-features --features sealed-http --lib \
    -- --ignored --exact "$case_name" --nocapture | tee "$scratch/run"
grep -Fq "test result: ok. 1 passed;" "$scratch/run"
