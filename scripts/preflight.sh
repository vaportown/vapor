#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Fast local pre-push check that catches formatting, repository hygiene,
# platform #[cfg] ledger increases, and unbounded socket test waits before CI.
set -euo pipefail

export PYTHONDONTWRITEBYTECODE=1
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

BASE_REF="${PLATFORM_LEDGER_BASE:-origin/main}"
if git -C "$ROOT_DIR" rev-parse --verify --quiet "$BASE_REF" >/dev/null; then
  export PLATFORM_LEDGER_BASE="$BASE_REF"
else
  unset PLATFORM_LEDGER_BASE
fi

# Release archives compare the packaged root help byte-for-byte. Catch a stale
# fixture before compiling every target. The CLI test still checks actual output.
echo "==> Checking the CLI help fixture..."
sed -n '/^vapor {VERSION} /,/^.*"$/p' "$ROOT_DIR/crates/vapor/src/help.rs" \
  | sed '$s/"$//' | diff -u "$ROOT_DIR/crates/vapor/tests/golden/help.txt" - || {
    echo 'For a deliberate change, run UPDATE_FIXTURES=1 cargo test -p vapor --lib help_matches_golden_file' >&2
    exit 1
  }

echo "==> Checking formatting..."
cargo fmt --manifest-path "$ROOT_DIR/Cargo.toml" --all -- --check

if [[ -n "${PLATFORM_LEDGER_BASE:-}" ]]; then
  echo "==> Checking expected behavior and operation counts..."
  (cd "$ROOT_DIR" && python3 -IB specs/test_observe.py && \
    python3 -IB specs/observe.py plan --base "$PLATFORM_LEDGER_BASE" --preserve --json >/dev/null)
fi

echo "==> Running scripts/verify-repo.sh (base: ${PLATFORM_LEDGER_BASE:-none})..."
bash "$ROOT_DIR/scripts/verify-repo.sh"

# Review evidence is checked prose too. Run after recording it, even when
# the code and the pinned index already passed an earlier comparison.
echo "==> Checking spec names, citations and the verification ledger..."
python3 -IB "$ROOT_DIR/scripts/preflight-spec.py" "${PLATFORM_LEDGER_BASE:-}"
if command -v cumulus >/dev/null && [[ -n "${PLATFORM_LEDGER_BASE:-}" ]]; then
  # A split paragraph can leave a claim behind even when its original
  # selector still resolves. Run the same coverage check as the CI scope job.
  (cd "$ROOT_DIR" && cumulus coverage --since "$PLATFORM_LEDGER_BASE" --fail-on-loss --fail-on-exclusion --candidates)
  # Source-only changes can invalidate an edit fixture or reopen a review.
  echo "==> Replaying source and documentation edits..."
  (cd "$ROOT_DIR" && cumulus test && python3 -IB scripts/check-journey-claims.py && python3 -IB scripts/check-readme-claims.py)
  (cd "$ROOT_DIR" && cumulus check --require-reviews --selectors --since "$PLATFORM_LEDGER_BASE")
fi

echo "==> Preflight OK."
