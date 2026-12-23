#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Release archives compare the packaged root help byte-for-byte. Catch a stale
# fixture before compiling every target. The CLI test still checks actual output.
echo "==> Checking the CLI help fixture..."
sed -n '/^vapor {VERSION} /,/^.*"$/p' "crates/vapor/src/help.rs" \
  | sed '$s/"$//' | diff -u "crates/vapor/tests/golden/help.txt" - || {
    echo 'For a deliberate change, run UPDATE_FIXTURES=1 cargo test -p vapor --lib help_matches_golden_file' >&2
    exit 1
  }

cargo fmt --all -- --check
bash scripts/verify-repo.sh
