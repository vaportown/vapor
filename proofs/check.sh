#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Builds the Lean 4 formalizations and differential oracle, verifies that the
# compile-time axiom audit catches planted `sorry` (public and private), user
# `axiom`, `native_decide`, and `@[implemented_by]` escape hatches. Checks the
# reviewed theorem signatures and runs the `vapor-core` differential suite.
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

# Run the audit explicitly, even on a cache hit or a narrowed lake target.
cat > "$TMP_AUDIT/contracts.lean" <<'LEAN'
import VaporProofs.Audit
import VaporProofs.Signatures
#audit_vapor_proofs
LEAN
lake env lean "$TMP_AUDIT/contracts.lean"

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
    echo "FAIL: planted cheat ($label) failed outside the Lean audit:" >&2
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
namespace VaporProofs.PlantedSorry
theorem fake : 1 = 2 := by sorry
end VaporProofs.PlantedSorry
#audit_vapor_proofs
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

# Substitute a well-typed but weaker theorem at the real expiry signature
# check. A missing check, a failure elsewhere, or a bad probe must fail CI.
expect_signature_rejection() {
  local label="$1" file="$TMP_AUDIT/$1.lean" out
  cat > "$TMP_AUDIT/probe"
  sed -e "/^namespace VaporProofs.Signatures$/r $TMP_AUDIT/probe" \
      -e 's/@VaporProofs.expire_preserves_tokensUnique/@planted/' \
      VaporProofs/Signatures.lean > "$file"
  if out="$(lake env lean "$file" 2>&1)" || ! grep -Fq 'Type mismatch' <<<"$out" ||
      ! grep -Fq 'planted' <<<"$out"; then
    echo "FAIL: expected a signature mismatch for $label" >&2
    echo "$out" >&2
    exit 1
  fi
}

expect_signature_rejection weakened_conclusion <<'LEAN'
theorem planted : True := by trivial
LEAN
expect_signature_rejection extra_hypothesis <<'LEAN'
theorem planted (s : PoolState) (now : Nat) (h : tokensUnique s) (_extra : False) :
    tokensUnique (expire s now) :=
  expire_preserves_tokensUnique s now h
LEAN

echo "Lean axiom audit self-test OK (rejected sorryAx, private sorryAx, user axiom, native_decide, and implemented_by)."
echo "Lean signature self-test OK (rejected weakened conclusion and extra hypothesis)."

VAPOR_LEAN_ORACLE="$ORACLE_BIN" cargo test --locked \
  --manifest-path "$ROOT_DIR/Cargo.toml" \
  -p vapor-core \
  --test lean_oracle \
  -- --format=pretty --color=never --test-threads=1 --show-output | tee "$TMP_AUDIT/oracle.log"

# A successful empty or filtered Rust test run is insufficient evidence.
for test in \
  differential_pool_ledger_state_machine_matches_lean_oracle \
  differential_rank_key_and_pool_order_match_lean_oracle \
  differential_issued_lease_handoffs_match_lean_oracle \
  meter::every_two_group_pattern_and_summary \
  meter::first_changed_meter_answers \
  meter::grouped_meter_and_lease_boundaries \
  quota_history::boundary_resets_limits_and_summaries \
  quota_history::differential_detect_resets_matches_lean_oracle \
  quota_history::differential_limit_reached_and_summarize_match_lean_oracle \
  ledger_comparison_rejects_corrupt_fields \
  oracle_lease_handoff_and_deadline_boundaries \
  oracle_catches_planted_rust_disagreements \
  private_profiles_and_the_default_match_lean_at_lease_expiry \
  wire_formatting_covers_rank_keys_and_commands
do
  if ! grep -Fxq "test $test ... ok" "$TMP_AUDIT/oracle.log"; then
    echo "FAIL: missing successful oracle test $test" >&2
    exit 1
  fi
done

# The workspace permits a missing oracle. Here a skipped comparison must fail.
if ! grep -Fxq "Antigravity profile lease choices matched Lean" "$TMP_AUDIT/oracle.log"; then
  echo "FAIL: missing Antigravity profile lease comparisons" >&2
  exit 1
fi
if ! grep -Fxq "96 grouped readings compared against Lean" "$TMP_AUDIT/oracle.log"; then
  echo "FAIL: no grouped meter comparisons ran" >&2
  exit 1
fi
if ! grep -Fxq "4 meter pairs compared against Lean" "$TMP_AUDIT/oracle.log"; then
  echo "FAIL: missing first-difference comparisons" >&2
  exit 1
fi
if ! grep -Fxq "quota_history boundary suite matched Lean" "$TMP_AUDIT/oracle.log"; then
  echo "FAIL: missing quota_history boundary comparisons" >&2
  exit 1
fi
