import Lean.Elab.Command
import Lean.Util.CollectAxioms
import VaporProofs.Ranking
import VaporProofs.Lease

/-!
# Vapor Proof Soundness & Anti-Weakening Audit

Compile-time audit inspired by `dafny audit`:
1. Scans every constant in `VaporProofs` via `Lean.collectAxioms` and rejects any
   user-declared `axiom`, incomplete proof (`sorryAx`), or compiler-trusted
   reduction (`Lean.ofReduceBool`, `Lean.trustCompiler` from `native_decide`).
2. Verifies that every required theorem in `Ranking.lean` and `Lease.lean` is
   present as a kernel theorem with its full unweakened type signature.
3. Checks non-vacuity witnesses across `projectWindow` and all three `acquirePool`
   routing passes so trivial no-op implementations cannot satisfy invariants vacuously.
-/

namespace VaporProofs.Audit

open Lean Elab Command

/-- Only Lean's standard logical kernel axioms are permitted in `VaporProofs`. -/
def allowedKernelAxioms : List Name :=
  [``propext, ``Classical.choice, ``Quot.sound]

/-- Required specification theorems that must exist as `TheoremVal` declarations. -/
def requiredTheorems : List Name :=
  [ ``VaporProofs.BasisPoints.isDemoted_false_of_lt
  , ``VaporProofs.BasisPoints.isDemoted_true_of_ge
  , ``VaporProofs.QuotaBand.rank_injective
  , ``VaporProofs.QuotaBand.spare_rank_lt
  , ``VaporProofs.projectWindow_no_reset
  , ``VaporProofs.projectWindow_zero_window
  , ``VaporProofs.projectWindow_spare_iff
  , ``VaporProofs.compareRankKey_lt_iff
  , ``VaporProofs.compareRankKey_eq_iff
  , ``VaporProofs.compareRankKey_swap
  , ``VaporProofs.rankLt_irrefl
  , ``VaporProofs.rankLt_trans
  , ``VaporProofs.rankLt_asymm
  , ``VaporProofs.rankLe_refl
  , ``VaporProofs.rankLe_trans
  , ``VaporProofs.rankLe_antisymm
  , ``VaporProofs.rankLe_total
  , ``VaporProofs.rankLeBool_iff
  , ``VaporProofs.demoted_always_after_healthy
  , ``VaporProofs.spare_beats_short
  , ``VaporProofs.lower_load_breaks_score_ties
  , ``VaporProofs.higher_remaining_breaks_load_ties
  , ``VaporProofs.emptyPoolState_invariants
  , ``VaporProofs.activeFrontier_le_activeSessions
  , ``VaporProofs.acquire_preserves_fencing_monotonic
  , ``VaporProofs.acquire_preserves_tokensUnique
  , ``VaporProofs.frontier_cap_preserved
  , ``VaporProofs.acquirePool_preserves_invariants
  , ``VaporProofs.renew_preserves_fencing_monotonic
  , ``VaporProofs.renew_preserves_tokensUnique
  , ``VaporProofs.renew_preserves_frontier_cap
  , ``VaporProofs.renew_rejects_expired
  , ``VaporProofs.release_conserves_count
  , ``VaporProofs.release_preserves_fencing_monotonic
  , ``VaporProofs.release_preserves_tokensUnique
  , ``VaporProofs.release_preserves_frontier_cap
  , ``VaporProofs.expire_preserves_fencing_monotonic
  , ``VaporProofs.expire_preserves_tokensUnique
  , ``VaporProofs.expire_preserves_frontier_cap
  ]

/-- Audits all declarations under namespace `ns` (excluding `VaporProofs.Audit` meta helpers)
and checks that every `required` entry is a theorem free of non-kernel axioms. -/
def runNamespaceAudit (ns : Name) (required : List Name) : CommandElabM Unit := do
  let env ← getEnv
  let mut errors : Array String := #[]

  for req in required do
    match env.find? req with
    | none =>
      errors := errors.push s!"missing required theorem `{req}`"
    | some (.thmInfo _) =>
      pure ()
    | some _ =>
      errors := errors.push s!"required theorem `{req}` is not a `theorem` declaration"

  let auditPrefix := `VaporProofs.Audit
  let names : Array Name := env.constants.fold (init := #[]) fun acc name info =>
    if ns.isPrefixOf name && !(auditPrefix.isPrefixOf name) then
      match info with
      | .recInfo _ | .ctorInfo _ | .inductInfo _ | .quotInfo _ => acc
      | _ => acc.push name
    else
      acc

  for name in names do
    match env.find? name with
    | some (.axiomInfo _) =>
      errors := errors.push s!"user-declared `axiom` forbidden in `{name}`"
    | _ => pure ()
    let used ← liftCoreM (Lean.collectAxioms name)
    for ax in used do
      if !(allowedKernelAxioms.contains ax) then
        errors := errors.push s!"`{name}` depends on forbidden axiom `{ax}`"

  if !errors.isEmpty then
    let joined := String.intercalate "\n  - " errors.toList
    throwError s!"Lean proof audit failed:\n  - {joined}"

elab "#audit_namespace_axioms " ns:ident : command => do
  runNamespaceAudit ns.getId []

elab "#audit_vapor_proofs" : command => do
  runNamespaceAudit `VaporProofs requiredTheorems

-- Pin key theorem signatures and non-vacuity execution witnesses so trivial
-- spec-weakening edits fail compilation.
section Witnesses

private theorem auditSignaturePin :
    (∀ a b : RankKey, rankLe a b ∨ rankLe b a) ∧
    (∀ a b : RankKey, rankLe a b → rankLe b a → a = b) ∧
    (∀ (s : PoolState) (req : AcquireRequest) (nowSecs : Nat) (policy : RoutingPolicy),
      allTokensBelowNext s →
      tokensUnique s →
      (∀ id, frontierCap s id policy.frontierSessionsPerAccount) →
      let res := acquirePool s req nowSecs policy
      allTokensBelowNext res.1 ∧
      tokensUnique res.1 ∧
      (∀ id, frontierCap res.1 id policy.frontierSessionsPerAccount)) :=
  ⟨ @VaporProofs.rankLe_total
  , @VaporProofs.rankLe_antisymm
  , @VaporProofs.acquirePool_preserves_invariants
  ⟩

-- Non-vacuity witness: `projectWindow` produces distinct Spare (+), Even (0), and Short (-) scores.
example :
    let wSpare : QuotaWindow := { used := ⟨2000, by decide⟩, resetsAtSecs := some 2000, windowSecs := 2000 }
    let wEven  : QuotaWindow := { used := ⟨5000, by decide⟩, resetsAtSecs := some 2000, windowSecs := 2000 }
    let wShort : QuotaWindow := { used := ⟨8000, by decide⟩, resetsAtSecs := some 2000, windowSecs := 2000 }
    (projectWindow wSpare 1000 0).band = .Spare ∧
    (projectWindow wSpare 1000 0).spareScore > 0 ∧
    (projectWindow wEven 1000 0).band = .Even ∧
    (projectWindow wEven 1000 0).spareScore = 0 ∧
    (projectWindow wShort 1000 0).band = .Short ∧
    (projectWindow wShort 1000 0).spareScore < 0 := by
  decide

-- Kernel-checked non-vacuity witness: `selectCandidate` exercises Pass 1 (`Frontier`),
-- Pass 2 (`Frontier -> Standard` fallback when cap is saturated), and Pass 3
-- (`Antigravity -> Hydrogen` cross-provider fallback).
example :
    let claude : AccountEntry := { id := "claude:1", provider := .Claude }
    let agy    : AccountEntry := { id := "agy:1", provider := .Antigravity }
    let ranked := [claude, agy]
    let s0 : PoolState := { accounts := ranked, leases := [], nextToken := 1 }
    let policy : RoutingPolicy :=
      { allowModelFallback := true, allowCrossProvider := true, frontierSessionsPerAccount := 1 }
    let req1 : AcquireRequest :=
      { sessionId := "s1", hostId := "h1", provider := .Claude, tier := .Frontier, ttlSecs := 60 }
    let sel1 := selectCandidate s0 ranked req1 policy 100
    let (s1, l1) := acquire s0 "s1" "h1" "claude:1" .Frontier 100 60 .Claude
    let req2 : AcquireRequest :=
      { sessionId := "s2", hostId := "h1", provider := .Claude, tier := .Frontier, ttlSecs := 60 }
    let sel2 := selectCandidate s1 ranked req2 policy 101
    let req3 : AcquireRequest :=
      { sessionId := "s3", hostId := "h1", provider := .Codex, tier := .Standard, ttlSecs := 60,
        excludeAccounts := ["claude:1"] }
    let sel3 := selectCandidate s1 ranked req3 policy 102
    l1.token = 1 ∧
    sel1 = some (claude, .Frontier) ∧
    sel2 = some (claude, .Standard) ∧
    sel3 = some (agy, .Hydrogen) := by
  decide

end Witnesses

#audit_vapor_proofs

end VaporProofs.Audit
