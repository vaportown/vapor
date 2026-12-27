#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
# Replay the Swift package imported by VaporCut and Vapor for Mac.
set -euo pipefail
cd "$(dirname "$0")/.."
pin=27a0cb0c72cbba4c08632a9fe9b8fd7d0e65a36c
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if git cat-file -e "$pin^{commit}" 2>/dev/null; then
    git archive "$pin" Package.swift swift | tar -xf - -C "$work"
else
    git init -q "$work/source"
    git -C "$work/source" fetch -q --depth=1 --no-tags https://github.com/vaportown/vapor.git "$pin"
    git -C "$work/source" archive "$pin" Package.swift swift | tar -xf - -C "$work"
fi
cp sdk/qt/tests/PinnedClient.swift "$work/swift/VaporAgentsTests/"
cp sdk/qt/tests/{agent-v1.json,fixture.py} "$work/"
swift test --package-path "$work" --filter pinnedDesktopClient
