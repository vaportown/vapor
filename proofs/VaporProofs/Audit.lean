import Lean.Elab.Command
import Lean.Util.CollectAxioms
import Lean.Compiler.ImplementedByAttr
import Lean.Compiler.CSimpAttr
import VaporProofs.Signatures

/-!
# Vapor Proof Soundness & Anti-Weakening Audit

Compile-time audit inspired by `dafny audit`:
1. Scans every constant in `VaporProofs` (normalizing `private` declarations via
   `Lean.privateToUserName`) with `Lean.collectAxioms`, rejecting any user-declared
   `axiom`, incomplete proof (`sorryAx`), or compiler-trusted reduction
   (`._native.native_decide.*`, `Lean.ofReduceBool`, `Lean.trustCompiler`).
2. Rejects `unsafe` definitions and native code-generation overrides
   (`@[implemented_by]`, `@[extern]`, and `@[csimp]`) in the audited namespace.
3. Checks the names and declaration kind of 43 specification theorems and four
   witnesses. `Signatures` and `auditSignaturePin` independently check the 43
   expected types. The examples cover ranking, selection, and meter differences.

These checks depend on the definitions used in the statements. They do not
verify code generation or Rust. `proofs/check.sh` separately compares the
compiled oracle with Rust on concrete examples and generated inputs.
-/

namespace VaporProofs.Witnesses

/-- Pins core specification theorem signatures against accidental hypothesis
strengthening or conclusion weakening. -/
theorem auditSignaturePin :
    (∀ a b : RankKey, rankLe a b ∨ rankLe b a) ∧
    (∀ a b : RankKey, rankLe a b → rankLe b a → a = b) ∧
    (∀ a b : RankKey, compareRankKey a b = .lt ↔ rankLt a b) ∧
    (∀ (healthyUsed demotedUsed : BasisPoints),
      healthyUsed.val < bpNinetyPercent →
      demotedUsed.val ≥ bpNinetyPercent →
      ∀ (b1 b2 : QuotaBand) (s1 s2 : Int) (act1 act2 rem1 rem2 : Nat) (id1 id2 : String),
        rankLt
          (mkRankKey healthyUsed b1 s1 act1 rem1 id1)
          (mkRankKey demotedUsed b2 s2 act2 rem2 id2)) ∧
    (∀ (s : PoolState) (req : AcquireRequest) (nowSecs : Nat) (policy : RoutingPolicy),
      allTokensBelowNext s →
      tokensUnique s →
      (∀ id, frontierCap s id policy.frontierSessionsPerAccount) →
      let res := acquirePool s req nowSecs policy
      allTokensBelowNext res.1 ∧
      tokensUnique res.1 ∧
      (∀ id, frontierCap res.1 id policy.frontierSessionsPerAccount)) ∧
    (∀ (s : PoolState) (tok : Nat),
      tokensUnique s →
      ((∃ l ∈ s.leases, l.token = tok) → (release s tok).leases.length + 1 = s.leases.length) ∧
      ((∀ l ∈ s.leases, l.token ≠ tok) → release s tok = s)) ∧
    (∀ (s : PoolState) (token nowSecs ttlSecs : Nat) (l : Lease),
      s.leases.find? (fun cur => cur.token == token) = some l →
      l.expiresAtSecs ≤ nowSecs →
      renew s token nowSecs ttlSecs = (s, false)) :=
  ⟨ @VaporProofs.rankLe_total
  , @VaporProofs.rankLe_antisymm
  , @VaporProofs.compareRankKey_lt_iff
  , @VaporProofs.demoted_always_after_healthy
  , @VaporProofs.acquirePool_preserves_invariants
  , @VaporProofs.release_conserves_count
  , @VaporProofs.renew_rejects_expired
  ⟩

/-- Non-vacuity witness: `projectWindow` produces distinct `Spare` (+), `Even` (0),
and `Short` (-) integer scores. -/
theorem witness_projectWindow_bands_and_signs :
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

/-- Kernel-checked non-vacuity witness: `selectCandidate` exercises Pass 1 (`Frontier`),
Pass 2 (`Frontier -> Standard` fallback when cap is saturated), and Pass 3
(`Antigravity -> Hydrogen` cross-provider fallback). -/
theorem witness_selectCandidate_three_passes :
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

end VaporProofs.Witnesses

namespace VaporProofs.Audit

open Lean Elab Command

/-- Only Lean's standard logical kernel axioms are permitted in `VaporProofs`. -/
def allowedKernelAxioms : List Name :=
  [``propext, ``Classical.choice, ``Quot.sound]

/-- Required specification and witness theorems that must exist as `TheoremVal` declarations. -/
def requiredTheorems : List Name :=
  [ ``VaporProofs.BasisPoints.isDemoted_false_of_lt
  , ``VaporProofs.BasisPoints.isDemoted_true_of_ge
  , ``VaporProofs.QuotaBand.rank_injective
  , ``VaporProofs.QuotaBand.spare_rank_lt
  , ``VaporProofs.projectWindow_no_reset
  , ``VaporProofs.projectWindow_zero_window
  , ``VaporProofs.projectWindow_expired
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
  , ``VaporProofs.meter_interval
  , ``VaporProofs.meter_deadline_iff
  , ``VaporProofs.meter_first_difference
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
  , ``VaporProofs.Witnesses.auditSignaturePin
  , ``VaporProofs.Witnesses.witness_meter_differences
  , ``VaporProofs.Witnesses.witness_projectWindow_bands_and_signs
  , ``VaporProofs.Witnesses.witness_selectCandidate_three_passes
  ]

/-- Audits every declaration (including `private` items via `Lean.privateToUserName`)
under namespace `ns` (excluding `VaporProofs.Audit` meta helpers), rejecting non-kernel
axioms, `unsafe` code, and native compiler overrides (`implemented_by`, `extern`, `csimp`). -/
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
    let userName := Lean.privateToUserName name
    if ns.isPrefixOf userName && !(auditPrefix.isPrefixOf userName) then
      match info with
      | .recInfo _ | .ctorInfo _ | .inductInfo _ | .quotInfo _ => acc
      | _ => acc.push name
    else
      acc

  if names.isEmpty then
    errors := errors.push s!"namespace `{ns}` contains no declarations to audit"

  for name in names do
    match env.find? name with
    | some info =>
      if let .axiomInfo _ := info then
        errors := errors.push s!"user-declared `axiom` forbidden in `{name}`"
      if info.isUnsafe then
        errors := errors.push s!"`unsafe` declaration forbidden in `{name}`"
    | none => pure ()
    if let some impl := Lean.Compiler.getImplementedBy? env name then
      errors := errors.push s!"`@[implemented_by {impl}]` override forbidden on `{name}`"
    if Lean.isExtern env name then
      errors := errors.push s!"`@[extern]` override forbidden on `{name}`"
    if Lean.Compiler.hasCSimpAttribute env name then
      errors := errors.push s!"`@[csimp]` override forbidden on `{name}`"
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

#audit_vapor_proofs

end VaporProofs.Audit
