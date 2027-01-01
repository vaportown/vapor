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
3. Checks the names and declaration kind of 67 specification theorems and six
   witnesses. `Signatures` and `auditSignaturePin` independently check the 67
   expected types. The examples cover the order, selection, meter differences,
   and quota history reset accounting.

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
    (∀ (five1 five2 week1 week2 : Option QuotaWindow) (nowSecs : Nat) (id1 id2 : String),
      (∀ w, five1 = some w → w.used.val < bpNinetyPercent ∨
        ∃ reset, w.resetsAtSecs = some reset ∧ reset ≤ nowSecs) →
      (∃ w, five2 = some w ∧ w.used.val ≥ bpNinetyPercent ∧
        ∀ reset, w.resetsAtSecs = some reset → nowSecs < reset) →
      rankLt (computeRankKey five1 week1 nowSecs id1)
        (computeRankKey five2 week2 nowSecs id2)) ∧
    (∀ (s : PoolState) (req : AcquireRequest) (nowSecs : Nat) (policy : RoutingPolicy)
        (reserve : Bool),
      allTokensBelowNext s →
      tokensUnique s →
      allTokensBelowNext (acquirePool s req nowSecs policy reserve).1 ∧
      tokensUnique (acquirePool s req nowSecs policy reserve).1 ∧
      (acquirePool s req nowSecs policy reserve).1.accounts = s.accounts ∧
      (acquirePool s req nowSecs policy reserve).1.leases =
        (acquirePool s req nowSecs policy reserve).2.toList ++ s.leases) ∧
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

/-- Non-vacuity witness: a login that resets soon goes before one that resets later, that
one before a login whose reset has passed, and one with a nearly full 5-hour limit last,
until its five hours are over. -/
theorem witness_rank_order :
    let halfWeek (reset : Nat) : Option QuotaWindow :=
      some { used := ⟨5000, by decide⟩, resetsAtSecs := some reset, windowSecs := 604800 }
    let nearlyFull (reset : Nat) : Option QuotaWindow :=
      some { used := ⟨9000, by decide⟩, resetsAtSecs := some reset, windowSecs := 18000 }
    let soon := computeRankKey none (halfWeek 2000) 1000 "d"
    let later := computeRankKey none (halfWeek 3000) 1000 "c"
    let passed := computeRankKey none (halfWeek 1000) 1000 "b"
    let demoted := computeRankKey (nearlyFull 1500) (halfWeek 2000) 1000 "a"
    let over := computeRankKey (nearlyFull 1000) (halfWeek 2500) 1000 "e"
    compareRankKey soon over = .lt ∧
    compareRankKey over later = .lt ∧
    compareRankKey later passed = .lt ∧
    compareRankKey passed demoted = .lt := by
  decide

/-- Kernel-checked non-vacuity witness: `selectCandidate` takes the login of the session's
own provider that resets soonest, and another provider's only when it may. A login waits
while another one has its host's slot. With the reserve on, work leaves a login that has a
tenth, and may use one with less beside it. -/
theorem witness_selectCandidate_choices :
    let week (used reset : Nat) : Option QuotaWindow :=
      some { used := .ofNatClamped used, resetsAtSecs := some reset, windowSecs := 604800 }
    let later : AccountEntry := { id := "a", weekly := week 4000 900000 }
    let sooner : AccountEntry := { id := "b", weekly := week 4000 500000 }
    let other : AccountEntry := { id := "c", provider := .Codex, weekly := week 4000 400000 }
    let tenth : AccountEntry := { id := "d", weekly := week 9000 500000 }
    let less : AccountEntry := { id := "e", weekly := week 9500 900000 }
    let onSlot (state : SlotState) : AccountEntry :=
      { id := "f", slot := some state, weekly := week 4000 300000 }
    let pick (accounts : List AccountEntry) (excluded : List String) (cross reserve : Bool) :=
      let req : AcquireRequest :=
        { sessionId := "s", hostId := "h", provider := .Claude, tier := .Frontier,
          ttlSecs := 60, excludeAccounts := excluded, allowCrossProvider := cross }
      let pool : PoolState := { accounts := accounts, leases := [], nextToken := 1 }
      (selectCandidate pool req { allowCrossProvider := true } reserve 1000).map (·.id)
    pick [later, sooner, other] [] true false = some "b" ∧
    pick [later, other] ["a"] true false = some "c" ∧
    pick [later, other] ["a"] false false = none ∧
    pick [later, onSlot .Active] [] false false = some "f" ∧
    pick [later, onSlot .Parked] [] false false = some "a" ∧
    pick [later, onSlot .Switching] [] false false = some "a" ∧
    pick [tenth] [] false false = some "d" ∧
    pick [tenth] [] false true = none ∧
    pick [tenth, less] [] false true = some "e" := by
  decide

/-- A private profile wins despite the later reset only on its own installation and for a
fresh Antigravity session. The shared slot can serve the other sessions. -/
theorem witness_profile_selection :
    let week (reset : Nat) : Option QuotaWindow :=
      some { used := .ofNatClamped 4000, resetsAtSecs := some reset, windowSecs := 604800 }
    let shared : AccountEntry :=
      { id := "a", provider := .Antigravity, slot := some .Active, weekly := week 300000 }
    let profile : AccountEntry :=
      { id := "z", provider := .Antigravity, slot := some .Profile, weekly := week 500000,
        origin := some "h", pinnedHost := some "h", agyDefault := true }
    let pick (other : AccountEntry) (expires : Nat) :=
      let req : AcquireRequest :=
        { sessionId := "s", hostId := "h", provider := .Antigravity, tier := .Frontier,
          ttlSecs := 60 }
      let lease : Lease :=
        { token := 1, sessionId := "s", hostId := "h", accountId := "a",
          provider := .Antigravity, tier := .Frontier, acquiredAtSecs := 900, expiresAtSecs := expires }
      let pool : PoolState := { accounts := [shared, other], leases := [lease], nextToken := 2 }
      (selectCandidate pool req {} false 1000).map (·.id)
    pick profile 1000 = some "z" ∧
    pick profile 1001 = some "a" ∧
    pick { profile with origin := some "remote" } 1000 = some "a" ∧
    pick { profile with pinnedHost := none } 1000 = some "a" ∧
    pick { profile with slot := some .InvalidProfile } 1000 = some "a" := by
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
  , ``VaporProofs.fiveHourDemoted_expired
  , ``VaporProofs.scheduledReset_no_reset
  , ``VaporProofs.scheduledReset_expired
  , ``VaporProofs.scheduledReset_active
  , ``VaporProofs.scheduledReset_without_week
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
  , ``VaporProofs.scheduled_before_unscheduled
  , ``VaporProofs.sooner_reset_first
  , ``VaporProofs.meter_interval
  , ``VaporProofs.meter_deadline_iff
  , ``VaporProofs.meter_first_difference
  , ``VaporProofs.emptyPoolState_invariants
  , ``VaporProofs.activeFrontier_le_activeSessions
  , ``VaporProofs.leavesReserve_iff
  , ``VaporProofs.acquire_preserves_fencing_monotonic
  , ``VaporProofs.acquire_preserves_tokensUnique
  , ``VaporProofs.acquire_counts
  , ``VaporProofs.acquirePool_preserves_invariants
  , ``VaporProofs.acquirePool_spec
  , ``VaporProofs.acquirePool_waits
  , ``VaporProofs.renew_preserves_fencing_monotonic
  , ``VaporProofs.renew_preserves_tokensUnique
  , ``VaporProofs.renew_preserves_counts
  , ``VaporProofs.renew_rejects_expired
  , ``VaporProofs.release_conserves_count
  , ``VaporProofs.release_preserves_fencing_monotonic
  , ``VaporProofs.release_preserves_tokensUnique
  , ``VaporProofs.release_never_adds
  , ``VaporProofs.expire_preserves_fencing_monotonic
  , ``VaporProofs.expire_preserves_tokensUnique
  , ``VaporProofs.expire_never_adds
  , ``VaporProofs.windowReset_non_falling_none
  , ``VaporProofs.windowReset_zero_use_immune
  , ``VaporProofs.windowReset_observed_jitter_immune
  , ``VaporProofs.windowReset_large_drop_triggers
  , ``VaporProofs.windowReset_rollover_triggers
  , ``VaporProofs.windowReset_claimed_full_triggers
  , ``VaporProofs.windowReset_claimed_subsumes_observed
  , ``VaporProofs.windowReset_soundness
  , ``VaporProofs.earlyBy_u64_saturating_equiv
  , ``VaporProofs.detectResets_none_before
  , ``VaporProofs.detectResets_rejects_backwards_clock
  , ``VaporProofs.detectResets_marks_valid
  , ``VaporProofs.limitReached_window_precedence
  , ``VaporProofs.compareSummaryKey_eq_iff
  , ``VaporProofs.compareSummaryKey_swap
  , ``VaporProofs.summaryKeyLt_trans
  , ``VaporProofs.summaryKeyLt_irrefl
  , ``VaporProofs.roundedMean_le_full
  , ``VaporProofs.roundedMean_list_le_full
  , ``VaporProofs.summarize_row_invariants
  , ``VaporProofs.summarize_strictly_sorted
  , ``VaporProofs.summarize_conserves_counts
  , ``VaporProofs.summarize_append_monotone
  , ``VaporProofs.Witnesses.auditSignaturePin
  , ``VaporProofs.Witnesses.witness_meter_differences
  , ``VaporProofs.Witnesses.witness_quota_history
  , ``VaporProofs.Witnesses.witness_rank_order
  , ``VaporProofs.Witnesses.witness_selectCandidate_choices
  , ``VaporProofs.Witnesses.witness_profile_selection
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
