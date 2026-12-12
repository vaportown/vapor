#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Builds the Lean 4 formalizations and differential oracle, verifies that the
# compile-time axiom audit catches planted `sorry` (public and private), user
# `axiom`, `native_decide`, and `@[implemented_by]` escape hatches, and runs the
# `vapor-core` differential proptest suite against `vapor-proofs-oracle`.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

if [[ -x "$HOME/.elan/bin/lake" ]]; then
  export PATH="$HOME/.elan/bin:$PATH"
fi

for tool in lake cargo; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "FAIL: required tool '$tool' not found on PATH" >&2
    exit 1
  fi
done

cd "$SCRIPT_DIR"
lake build

ORACLE_BIN="$SCRIPT_DIR/.lake/build/bin/vapor-proofs-oracle"
if [[ ! -x "$ORACLE_BIN" && -x "${ORACLE_BIN}.exe" ]]; then
  ORACLE_BIN="${ORACLE_BIN}.exe"
fi
if [[ ! -x "$ORACLE_BIN" ]]; then
  echo "FAIL: expected Lean oracle binary at $ORACLE_BIN" >&2
  exit 1
fi

# Self-test the compile-time audit (`VaporProofs/Audit.lean`) against planted
# escape hatches so an audit regression cannot silently pass.
TMP_AUDIT="$(mktemp -d)"
trap 'rm -rf "$TMP_AUDIT"' EXIT

expect_audit_rejection() {
  local label="$1"
  local expected_msg="$2"
  local file="$TMP_AUDIT/${label}.lean"
  cat > "$file"
  local out
  if out="$(lake env lean "$file" 2>&1)"; then
    echo "FAIL: Lean axiom audit did not reject planted cheat ($label)" >&2
    exit 1
  fi
  if ! grep -Fq "Lean proof audit failed:" <<<"$out"; then
    echo "FAIL: planted cheat ($label) failed outside #audit_namespace_axioms:" >&2
    echo "$out" >&2
    exit 1
  fi
  if ! grep -Fq "$expected_msg" <<<"$out"; then
    echo "FAIL: planted cheat ($label) failed without expected message '$expected_msg':" >&2
    echo "$out" >&2
    exit 1
  fi
}

expect_audit_rejection "sorry_cheat" "depends on forbidden axiom \`sorryAx\`" <<'LEAN'
import VaporProofs.Audit
namespace PlantedSorry
theorem fake : 1 = 2 := by sorry
end PlantedSorry
#audit_namespace_axioms PlantedSorry
LEAN

expect_audit_rejection "private_sorry_cheat" "depends on forbidden axiom \`sorryAx\`" <<'LEAN'
import VaporProofs.Audit
namespace PlantedPrivateSorry
private theorem secretFake : 1 = 2 := by sorry
end PlantedPrivateSorry
#audit_namespace_axioms PlantedPrivateSorry
LEAN

expect_audit_rejection "user_axiom_cheat" "user-declared \`axiom\` forbidden" <<'LEAN'
import VaporProofs.Audit
namespace PlantedAxiom
axiom magic : False
theorem fake : 1 = 2 := False.elim magic
end PlantedAxiom
#audit_namespace_axioms PlantedAxiom
LEAN

expect_audit_rejection "native_decide_cheat" "depends on forbidden axiom" <<'LEAN'
import VaporProofs.Audit
namespace PlantedNativeDecide
theorem fast_bool : (List.range 10).length = 10 := by native_decide
end PlantedNativeDecide
#audit_namespace_axioms PlantedNativeDecide
LEAN

expect_audit_rejection "implemented_by_cheat" "@[implemented_by" <<'LEAN'
import VaporProofs.Audit
namespace PlantedImplBy
def bad (x : Nat) : Nat := x + 1
@[implemented_by bad]
def good (x : Nat) : Nat := x
theorem good_id (x : Nat) : good x = x := rfl
end PlantedImplBy
#audit_namespace_axioms PlantedImplBy
LEAN

echo "Lean axiom audit self-test OK (rejected sorryAx, private sorryAx, user axiom, native_decide, and implemented_by)."

VAPOR_LEAN_ORACLE="$ORACLE_BIN" cargo test \
  --manifest-path "$ROOT_DIR/Cargo.toml" \
  -p vapor-core \
  --test lean_oracle \
  -- --nocapture
