# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set shell := ["bash", "-euo", "pipefail", "-c"]

vlint_pkg := "https://github.com/vaportown/vlint/releases/download/v0.9.3/vaportown-vlint-0.9.3.tgz"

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
vlint-walks *goals:
    #!/usr/bin/env bash
    set -euo pipefail
    bunx --package "{{vlint_pkg}}" vlint map --summary
    if [[ -n "{{goals}}" ]]; then
        bunx --package "{{vlint_pkg}}" vlint walk {{goals}}
    else
        bunx --package "{{vlint_pkg}}" vlint walk \
            find-session \
            start-session \
            inspect-pool \
            read-compact-projects \
            edit-long-prompt \
            read-forum \
            read-markdown \
            inspect-workflow \
            review-sessions \
            dictate-prompt \
            terminal-voice \
            session-lens \
            edit-draft-with-lens \
            view-plugin-canvas \
            workspace-pages \
            terminal-pointer \
            steer-mission
    fi

# Check documentation claims and review evidence against origin/main.
cumulus:
    cumulus check --require-reviews --since origin/main
