import VaporProofs.Ranking
import VaporProofs.Meter

/-!
These are reviewed consumer types for the specification theorems. Together with
the seven types in `Witnesses.auditSignaturePin`, they cover the 44 results in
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

example : ∀ (w : QuotaWindow) (reset now : Nat), w.resetsAtSecs = some reset → reset ≤ now →
    fiveHourDemoted (some w) now = false :=
  @VaporProofs.fiveHourDemoted_expired
example : ∀ (five : Option QuotaWindow) (w : QuotaWindow) (now : Nat), w.resetsAtSecs = none →
    scheduledReset five (some w) now = none :=
  @VaporProofs.scheduledReset_no_reset
example : ∀ (five : Option QuotaWindow) (w : QuotaWindow) (reset now : Nat),
    w.resetsAtSecs = some reset → reset ≤ now → scheduledReset five (some w) now = none :=
  @VaporProofs.scheduledReset_expired
example : ∀ (five : Option QuotaWindow) (w : QuotaWindow) (reset now : Nat),
    w.resetsAtSecs = some reset → now < reset →
    scheduledReset five (some w) now = some reset :=
  @VaporProofs.scheduledReset_active
example : ∀ (five : QuotaWindow) (now : Nat),
    scheduledReset (some five) none now = scheduledReset none (some five) now :=
  @VaporProofs.scheduledReset_without_week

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

example : ∀ (five1 five2 week1 week2 : Option QuotaWindow) (now reset : Nat) (i j : String),
    (computeRankKey five1 week1 now i).demoted = (computeRankKey five2 week2 now j).demoted →
    scheduledReset five1 week1 now = some reset → scheduledReset five2 week2 now = none →
    rankLt (computeRankKey five1 week1 now i) (computeRankKey five2 week2 now j) :=
  @VaporProofs.scheduled_before_unscheduled
example : ∀ (five1 five2 week1 week2 : Option QuotaWindow) (now r q : Nat) (i j : String),
    (computeRankKey five1 week1 now i).demoted = (computeRankKey five2 week2 now j).demoted →
    scheduledReset five1 week1 now = some r → scheduledReset five2 week2 now = some q → r < q →
    rankLt (computeRankKey five1 week1 now i) (computeRankKey five2 week2 now j) :=
  @VaporProofs.sooner_reset_first

example : allTokensBelowNext emptyPoolState ∧ tokensUnique emptyPoolState ∧
    ∀ id, activeSessions emptyPoolState id = 0 :=
  @VaporProofs.emptyPoolState_invariants
example : ∀ (s : PoolState) (id : String), activeFrontier s id ≤ activeSessions s id :=
  @VaporProofs.activeFrontier_le_activeSessions
example : ∀ (s : PoolState) (acc : AccountEntry) (now : Nat),
    leavesReserve s acc now = true ↔
      (∀ left, leftAt acc (now + reserveEndsSecs) = some left → reserveBps < left) ∨
      ∃ other ∈ s.accounts, other.id ≠ acc.id ∧ other.ready = true ∧
        ∃ left, leftAt other now = some left ∧ reserveBps ≤ left :=
  @VaporProofs.leavesReserve_iff
example : ∀ (s : PoolState) (session host id : String) (tier : ModelTier)
    (now ttl : Nat) (p : ProviderKind), allTokensBelowNext s →
    let res := acquire s session host id tier now ttl p
    s.nextToken < res.1.nextToken ∧ res.2.token = s.nextToken ∧ allTokensBelowNext res.1 :=
  @VaporProofs.acquire_preserves_fencing_monotonic
example : ∀ (s : PoolState) (session host id : String) (tier : ModelTier)
    (now ttl : Nat) (p : ProviderKind), allTokensBelowNext s → tokensUnique s →
    tokensUnique (acquire s session host id tier now ttl p).1 :=
  @VaporProofs.acquire_preserves_tokensUnique
example : ∀ (s : PoolState) (session host account : String) (tier : ModelTier)
    (now ttl : Nat) (p : ProviderKind) (id : String),
    activeSessions (acquire s session host account tier now ttl p).1 id =
      activeSessions s id + (if account = id then 1 else 0) ∧
    activeFrontier (acquire s session host account tier now ttl p).1 id =
      activeFrontier s id + (if account = id ∧ tier = .Frontier then 1 else 0) :=
  @VaporProofs.acquire_counts
example : ∀ (s : PoolState) (req : AcquireRequest) (now : Nat) (policy : RoutingPolicy)
    (reserve : Bool) (l : Lease),
    (acquirePool s req now policy reserve).2 = some l →
    l.tier = req.tier ∧
    ∃ acc ∈ s.accounts, acc.id = l.accountId ∧ acc.provider = l.provider ∧
      mayServe s req reserve now acc = true ∧
      (acc.provider = req.provider ∨
        (policy.allowCrossProvider = true ∧ req.allowCrossProvider = true ∧
          ∀ own ∈ s.accounts, own.provider = req.provider →
            mayServe s req reserve now own = false)) ∧
      ∀ other ∈ s.accounts, mayServe s req reserve now other = true →
        (other.provider = req.provider ↔ acc.provider = req.provider) →
        rankLe (accountRankKey acc now) (accountRankKey other now) :=
  @VaporProofs.acquirePool_spec
example : ∀ (s : PoolState) (req : AcquireRequest) (now : Nat) (policy : RoutingPolicy)
    (reserve : Bool), (acquirePool s req now policy reserve).2 = none →
    (acquirePool s req now policy reserve).1 = s ∧
    ∀ acc ∈ s.accounts, mayServe s req reserve now acc = true →
      acc.provider ≠ req.provider ∧
      (policy.allowCrossProvider && req.allowCrossProvider) = false :=
  @VaporProofs.acquirePool_waits

example : ∀ (s : PoolState) (tok now ttl : Nat), allTokensBelowNext s →
    allTokensBelowNext (renew s tok now ttl).1 :=
  @VaporProofs.renew_preserves_fencing_monotonic
example : ∀ (s : PoolState) (tok now ttl : Nat), tokensUnique s →
    tokensUnique (renew s tok now ttl).1 :=
  @VaporProofs.renew_preserves_tokensUnique
example : ∀ (s : PoolState) (id : String) (tok now ttl : Nat),
    activeSessions (renew s tok now ttl).1 id = activeSessions s id ∧
    activeFrontier (renew s tok now ttl).1 id = activeFrontier s id :=
  @VaporProofs.renew_preserves_counts

example : ∀ (s : PoolState) (tok : Nat), allTokensBelowNext s → allTokensBelowNext (release s tok) :=
  @VaporProofs.release_preserves_fencing_monotonic
example : ∀ (s : PoolState) (tok : Nat), tokensUnique s → tokensUnique (release s tok) :=
  @VaporProofs.release_preserves_tokensUnique
example : ∀ (s : PoolState) (id : String) (tok : Nat),
    activeSessions (release s tok) id ≤ activeSessions s id ∧
    activeFrontier (release s tok) id ≤ activeFrontier s id :=
  @VaporProofs.release_never_adds

example : ∀ (s : PoolState) (now : Nat), allTokensBelowNext s → allTokensBelowNext (expire s now) :=
  @VaporProofs.expire_preserves_fencing_monotonic
example : ∀ (s : PoolState) (now : Nat), tokensUnique s → tokensUnique (expire s now) :=
  @VaporProofs.expire_preserves_tokensUnique
example : ∀ (s : PoolState) (id : String) (now : Nat),
    activeSessions (expire s now) id ≤ activeSessions s id ∧
    activeFrontier (expire s now) id ≤ activeFrontier s id :=
  @VaporProofs.expire_never_adds

end VaporProofs.Signatures
