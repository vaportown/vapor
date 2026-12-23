# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set shell := ["bash", "-euo", "pipefail", "-c"]
set positional-arguments

default:
    @just --list

# Run the local checks before committing.
check: verify fmt-check clippy test

# Check the spec, tracked files, workflows, and crate dependencies.
verify:
    bash scripts/verify-repo.sh

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

clippy:
    cargo clippy --locked --workspace --all-targets -- -D warnings

test:
    cargo test --locked --workspace

# Run the terminal and daemon tests that wait on other processes.
long-tests:
    bash scripts/long-tests.sh pty daemon_api vapord_lib

# Try a first start with a temporary home and daemon socket.
onboarding *args:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --locked --bin vapor --bin vapord
    tmp="$(mktemp -d "${TMPDIR:-/tmp}/vapor-onboarding.XXXXXX")"
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/config" "$tmp/data" "$tmp/state"
    HOME="$tmp" \
    XDG_CONFIG_HOME="$tmp/config" \
    XDG_DATA_HOME="$tmp/data" \
    XDG_STATE_HOME="$tmp/state" \
    VAPOR_DAEMON_URL="unix://$tmp/vapor.sock" \
    "${CARGO_TARGET_DIR:-target}/debug/vapor" "$@"
