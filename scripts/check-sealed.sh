#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail
cd "$(dirname "$0")/.."

# These features are independent of the library's default, SDK, and release builds.
client=(-p vapor-store -p vapor-files -p vapor-app-core --locked --no-default-features
    --features vapor-store/sealed-sync,vapor-files/sealed-files,vapor-app-core/sealed-http)
cargo test "${client[@]}" --lib sealed
cargo clippy "${client[@]}" --all-targets --no-deps -- -D warnings

bash scripts/build-sealed-verifier.sh --lint
