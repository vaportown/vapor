import VaporProofs.Ranking
import VaporProofs.Meter

/-!
These are reviewed consumer types for the specification theorems. Together with
the seven types in `Witnesses.auditSignaturePin`, they cover the 43 results in
`Audit.requiredTheorems`. The kernel must accept each named theorem directly at
its expected type. Keep the expected types independent of the declarations.
-/

namespace VaporProofs.Signatures

example : ∀ (a : AccountEntry) (now : Nat),
    accountLimited a now = true ↔ a.observedAtSecs ≤ now ∧ now < meterEnd a :=
  @VaporProofs.meter_interval
example : ∀ (a : AccountEntry) (now deadline : Nat),
    now ≤ 2 ^ 64 - 1 → accountLimited a now = true →
      (deadline = min (2 ^ 64 - 1) (meterEnd a) ↔
        now ≤ deadline ∧ deadline ≤ 2 ^ 64 - 1 ∧
        (∀ u, now ≤ u → u < deadline → accountLimited a u = true) ∧
        (deadline < 2 ^ 64 - 1 → accountLimited a deadline = false)) :=
  @VaporProofs.meter_deadline_iff
example : ∀ {α : Type} [DecidableEq α] (view : AccountEntry → Bool → α)
    (a b : AccountEntry) (through : Nat),
    (∃ first, firstMeterDifference view a b = some first ∧ first ≤ through) ↔
    ∃ now, now ≤ through ∧ now < 2 ^ 64 ∧
      view a (accountLimited a now) ≠ view b (accountLimited b now) :=
  @VaporProofs.meter_first_difference

example : ∀ bp : BasisPoints, bp.val < bpNinetyPercent → bp.isDemoted = false :=
  @VaporProofs.BasisPoints.isDemoted_false_of_lt
example : ∀ bp : BasisPoints, bp.val ≥ bpNinetyPercent → bp.isDemoted = true :=
  @VaporProofs.BasisPoints.isDemoted_true_of_ge
example : ∀ a b : QuotaBand, a.rank = b.rank → a = b :=
  @VaporProofs.QuotaBand.rank_injective
example : ∀ b : QuotaBand, b ≠ .Spare → QuotaBand.Spare.rank < b.rank :=
  @VaporProofs.QuotaBand.spare_rank_lt

example : ∀ (w : QuotaWindow) (now active : Nat), w.resetsAtSecs = none →
    projectWindow w now active =
      { band := .Unknown, spareScore := 0, remainingBps := w.used.remaining } :=
  @VaporProofs.projectWindow_no_reset
example : ∀ (w : QuotaWindow) (now active : Nat), w.windowSecs = 0 →
    (projectWindow w now active).band = .Unknown ∧
    (projectWindow w now active).spareScore = 0 :=
  @VaporProofs.projectWindow_zero_window
example : ∀ (w : QuotaWindow) (reset now active : Nat),
    w.resetsAtSecs = some reset → w.windowSecs ≠ 0 → reset ≤ now →
    projectWindow w now active = { band := .Unknown, spareScore := 0, remainingBps := 0 } :=
  @VaporProofs.projectWindow_expired
example : ∀ (w : QuotaWindow) (reset now active : Nat),
    w.resetsAtSecs = some reset → w.windowSecs ≠ 0 → now < reset →
    ((projectWindow w now active).band = .Spare ↔
      bpFull * Nat.min (reset - now) w.windowSecs < w.used.remaining * w.windowSecs) :=
  @VaporProofs.projectWindow_spare_iff

example : ∀ a b : RankKey, compareRankKey a b = .eq ↔ a = b :=
  @VaporProofs.compareRankKey_eq_iff
example : ∀ a b : RankKey, compareRankKey b a = (compareRankKey a b).swap :=
  @VaporProofs.compareRankKey_swap
example : ∀ a : RankKey, ¬rankLt a a := @VaporProofs.rankLt_irrefl
example : ∀ a b c : RankKey, rankLt a b → rankLt b c → rankLt a c :=
  @VaporProofs.rankLt_trans
example : ∀ a b : RankKey, rankLt a b → rankLt b a → False :=
  @VaporProofs.rankLt_asymm
example : ∀ a : RankKey, rankLe a a := @VaporProofs.rankLe_refl
example : ∀ a b c : RankKey, rankLe a b → rankLe b c → rankLe a c :=
  @VaporProofs.rankLe_trans
example : ∀ a b : RankKey, rankLeBool a b = true ↔ rankLe a b :=
  @VaporProofs.rankLeBool_iff

example : ∀ u v : BasisPoints, u.val < bpNinetyPercent → v.val < bpNinetyPercent →
    ∀ other : QuotaBand, other ≠ .Spare →
    ∀ (s t : Int) (a b r q : Nat) (i j : String),
    rankLt (mkRankKey u .Spare s a r i) (mkRankKey v other t b q j) :=
  @VaporProofs.spare_beats_short
example : ∀ (d : Bool) (band : QuotaBand) (score : Int) (a b : Nat), a < b →
    ∀ (r q : Nat) (i j : String),
    rankLt ⟨d, band, score, a, r, i⟩ ⟨d, band, score, b, q, j⟩ :=
  @VaporProofs.lower_load_breaks_score_ties
example : ∀ (d : Bool) (band : QuotaBand) (score : Int) (a r q : Nat), q < r →
    ∀ i j : String, rankLt ⟨d, band, score, a, r, i⟩ ⟨d, band, score, a, q, j⟩ :=
  @VaporProofs.higher_remaining_breaks_load_ties

example : allTokensBelowNext emptyPoolState ∧ tokensUnique emptyPoolState ∧
    ∀ id cap, frontierCap emptyPoolState id cap :=
  @VaporProofs.emptyPoolState_invariants
example : ∀ (s : PoolState) (id : String), activeFrontier s id ≤ activeSessions s id :=
  @VaporProofs.activeFrontier_le_activeSessions
example : ∀ (s : PoolState) (session host id : String) (tier : ModelTier)
    (now ttl : Nat) (p : ProviderKind), allTokensBelowNext s →
    let res := acquire s session host id tier now ttl p
    s.nextToken < res.1.nextToken ∧ res.2.token = s.nextToken ∧ allTokensBelowNext res.1 :=
  @VaporProofs.acquire_preserves_fencing_monotonic
example : ∀ (s : PoolState) (session host id : String) (tier : ModelTier)
    (now ttl : Nat) (p : ProviderKind), allTokensBelowNext s → tokensUnique s →
    tokensUnique (acquire s session host id tier now ttl p).1 :=
  @VaporProofs.acquire_preserves_tokensUnique
example : ∀ (s : PoolState) (session host id : String)
    (now ttl cap : Nat) (p : ProviderKind), activeFrontier s id < cap →
    frontierCap (acquire s session host id .Frontier now ttl p).1 id cap :=
  @VaporProofs.frontier_cap_preserved

example : ∀ (s : PoolState) (tok now ttl : Nat), allTokensBelowNext s →
    allTokensBelowNext (renew s tok now ttl).1 :=
  @VaporProofs.renew_preserves_fencing_monotonic
example : ∀ (s : PoolState) (tok now ttl : Nat), tokensUnique s →
    tokensUnique (renew s tok now ttl).1 :=
  @VaporProofs.renew_preserves_tokensUnique
example : ∀ (s : PoolState) (id : String) (tok now ttl cap : Nat), frontierCap s id cap →
    frontierCap (renew s tok now ttl).1 id cap :=
  @VaporProofs.renew_preserves_frontier_cap

example : ∀ (s : PoolState) (tok : Nat), allTokensBelowNext s → allTokensBelowNext (release s tok) :=
  @VaporProofs.release_preserves_fencing_monotonic
example : ∀ (s : PoolState) (tok : Nat), tokensUnique s → tokensUnique (release s tok) :=
  @VaporProofs.release_preserves_tokensUnique
example : ∀ (s : PoolState) (id : String) (tok cap : Nat), frontierCap s id cap →
    frontierCap (release s tok) id cap :=
  @VaporProofs.release_preserves_frontier_cap

example : ∀ (s : PoolState) (now : Nat), allTokensBelowNext s → allTokensBelowNext (expire s now) :=
  @VaporProofs.expire_preserves_fencing_monotonic
example : ∀ (s : PoolState) (now : Nat), tokensUnique s → tokensUnique (expire s now) :=
  @VaporProofs.expire_preserves_tokensUnique
example : ∀ (s : PoolState) (id : String) (now cap : Nat), frontierCap s id cap →
    frontierCap (expire s now) id cap :=
  @VaporProofs.expire_preserves_frontier_cap

end VaporProofs.Signatures
