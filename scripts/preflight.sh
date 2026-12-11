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

echo "==> Checking formatting..."
cargo fmt --manifest-path "$ROOT_DIR/Cargo.toml" --all -- --check

echo "==> Running scripts/verify-repo.sh (base: ${PLATFORM_LEDGER_BASE:-none})..."
bash "$ROOT_DIR/scripts/verify-repo.sh"

echo "==> Preflight OK."
