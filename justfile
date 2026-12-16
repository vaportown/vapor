# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set shell := ["bash", "-euo", "pipefail", "-c"]

vlint_pkg := "https://github.com/vaportown/vlint/releases/download/v0.10.0/vaportown-vlint-0.10.0.tgz"

# List available recipes.
default:
    @just --list

# Run the full local verification gate before committing.
check: verify
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

# Format every workspace crate.
fmt:
    cargo fmt --all

# Lint every workspace target with warnings treated as errors.
clippy:
    cargo clippy --workspace --all-targets -- -D warnings

# Run the sub-5-second workspace test suite.
test:
    cargo test --workspace

# Run the slow and ignored test suite omitted from the timed run.
long-tests:
    bash scripts/long-tests.sh

# Run repository hygiene and architectural boundary checks.
verify:
    bash scripts/verify-repo.sh

# Launch the CLI against an isolated temporary home and socket to test first-run UX.
onboarding *args:
    #!/usr/bin/env bash
    set -euo pipefail
    tmp="$(mktemp -d "${TMPDIR:-/tmp}/vapor-onboarding.XXXXXX")"
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/config" "$tmp/data" "$tmp/state"
    echo "Isolated onboarding environment: $tmp"
    HOME="$tmp" \
    XDG_CONFIG_HOME="$tmp/config" \
    XDG_DATA_HOME="$tmp/data" \
    XDG_STATE_HOME="$tmp/state" \
    VAPOR_DAEMON_URL="unix://$tmp/vapor.sock" \
    cargo run -p vapor -- {{args}}

# Replay the pinned terminal UI vlint journeys (or pass specific goal names).
[positional-arguments]
vlint-walks *goals:
    #!/usr/bin/env bash
    set -euo pipefail
    bunx --package "{{vlint_pkg}}" vlint map --summary
    goals=("$@")
    if (( $# == 0 )); then
        names=$(bun -e '
            const { journeys } = require("./vlint.journeys.json");
            const ids = Object.keys(journeys).filter(id => journeys[id].run.includes("vapor-tui"));
            console.log(ids.join(" "));
        ')
        read -r -a goals <<< "$names"
    fi
    bunx --package "{{vlint_pkg}}" vlint walk "${goals[@]}"

# Check documentation claims and review evidence against origin/main.
cumulus:
    cumulus check --require-reviews --since origin/main
