#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail
cd "$(dirname "$0")/.."

# Compile from the workspace lock so the verifier uses the device library
# version clients test. The Wasm build has no native or random imports.
target=wasm32-unknown-unknown
output="${CARGO_TARGET_DIR:-target}/relay-verifier"
args=(-p vapor-relay-verifier --features wasm-verifier --locked --release
    --target "$target" --target-dir "$output")
if [[ "${1:-}" == --lint ]]; then
    cargo clippy "${args[@]}" --no-deps -- -D warnings
fi
# Keep the native workspace test target an ordinary library. Only the
# standalone Wasm module needs the C ABI and its own linker step.
cargo rustc "${args[@]}" --lib --crate-type cdylib
node --input-type=module - "$output/$target/release/vapor_relay_verifier.wasm" <<'JS'
import {readFileSync} from "node:fs";
import assert from "node:assert/strict";
const module = new WebAssembly.Module(readFileSync(process.argv[2]));
assert.deepEqual(WebAssembly.Module.imports(module), []);
assert.equal(new WebAssembly.Instance(module).exports.vapor_group_abi(), 1);
JS
