#!/usr/bin/env bash
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Source this file before building a runtime for either distribution.
# Keep the crate, version and filename in diagnostics. Fetch first so
# this works on a new runner, including a Cargo home with spaces.
remap_registry_paths() {
  local sep=$'\x1f' flags src
  local original=${RUSTFLAGS:-}
  cargo fetch --locked --target "$1" || return
  flags=${CARGO_ENCODED_RUSTFLAGS:-${original// /$sep}}
  for src in "${CARGO_HOME:-$HOME/.cargo}"/registry/src/index.crates.io-*; do
    [[ -d "$src" ]] || continue
    flags+="${flags:+$sep}--remap-path-prefix=$src=/cargo"
  done
  export CARGO_ENCODED_RUSTFLAGS="$flags"
}

remap_registry_paths "$1"
