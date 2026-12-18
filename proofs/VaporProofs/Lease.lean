import VaporProofs.Ranking

/-!
# Vapor Pool Lease & Fencing Formalization

Formalizes `PoolState` (`accounts`, `leases`, `nextToken`), exact three-pass
ranked pool acquisition (`acquirePool`), direct lease issuance (`acquire`),
TTL renewal (`renew`), release (`release`), and expiry (`expire`), matching
`crates/vapor-core/src/lease.rs`.

Proves monotonic fencing tokens, token uniqueness, lease count conservation and
idempotency on release, `activeFrontier ≤ activeSessions`, renewal safety, and
end-to-end preservation of per-account frontier session caps across all three
`acquirePool` routing passes.
-/

namespace VaporProofs

/-- Provider harness kind matching `vapor_proto::ProviderKind`. -/
inductive ProviderKind where
  | Claude
  | Codex
  | Antigravity
deriving DecidableEq, Repr

/-- Logical model tier for a leased session matching `vapor_proto::ModelTier`. -/
inductive ModelTier where
  | Frontier
  | Standard
  | Hydrogen
deriving DecidableEq, Repr

/-- The five-hour and weekly windows of one quota pool. -/
abbrev QuotaGroup := Option QuotaWindow × Option QuotaWindow

/-- Enrolled account summary in the pool state. -/
structure AccountEntry where
  id             : String
  provider       : ProviderKind := .Claude
  ready          : Bool := true
  pinnedHost     : Option String := none
  supportsImages : Bool := true
  observedAtSecs : Nat := 0
  fiveHour       : Option QuotaWindow := none
  weekly         : Option QuotaWindow := none
  groups         : List QuotaGroup := []
deriving DecidableEq, Repr

/-- Active lease binding a session to a pooled account with a monotonic fencing token. -/
structure Lease where
  token          : Nat
  sessionId      : String
  hostId         : String
  accountId      : String
  provider       : ProviderKind := .Claude
  tier           : ModelTier
  acquiredAtSecs : Nat
  expiresAtSecs  : Nat
deriving DecidableEq, Repr

/-- Routing policy controlling fallback and per-account frontier concurrency caps. -/
structure RoutingPolicy where
  allowModelFallback         : Bool := true
  allowCrossProvider         : Bool := true
  frontierSessionsPerAccount : Nat := 1
deriving DecidableEq, Repr

/-- Lease acquisition request matching `vapor_proto::AcquireLeaseRequest`. -/
structure AcquireRequest where
  sessionId          : String
  hostId             : String
  provider           : ProviderKind
  tier               : ModelTier
  ttlSecs            : Nat
  hasQueuedImages    : Bool := false
  excludeAccounts    : List String := []
  allowModelFallback : Bool := true
  allowCrossProvider : Bool := true
deriving DecidableEq, Repr

/-- Pool state maintained by `PoolLedger` in `vapor-core`. -/
structure PoolState where
  accounts  : List AccountEntry
  leases    : List Lease
  nextToken : Nat
deriving DecidableEq, Repr

/-- Initial empty ledger whose first issued token is `1`, matching `PoolLedger::new()`. -/
def emptyPoolState : PoolState :=
  { accounts := [], leases := [], nextToken := 1 }

/-- Predicate: every live lease token is strictly less than `nextToken`. -/
def allTokensBelowNext (s : PoolState) : Prop :=
  ∀ l ∈ s.leases, l.token < s.nextToken

/-- Predicate: all live leases have pairwise distinct fencing tokens. -/
def tokensUnique (s : PoolState) : Prop :=
  (s.leases.map Lease.token).Nodup

/-- Number of active leases currently held for `accountId`. -/
def activeSessions (s : PoolState) (accountId : String) : Nat :=
  (s.leases.filter fun l => l.accountId == accountId).length

/-- Number of active `Frontier`-tier leases currently held for `accountId`. -/
def activeFrontier (s : PoolState) (accountId : String) : Nat :=
  (s.leases.filter fun l => l.accountId == accountId && l.tier == ModelTier.Frontier).length

/-- Frontier concurrency cap invariant for a given account. -/
def frontierCap (s : PoolState) (accountId : String) (cap : Nat) : Prop :=
  activeFrontier s accountId ≤ cap

/-- Freshness horizon (15 minutes) for resetless full quota windows. -/
def freshWindowSecs : Nat := 900

/-- Whether a quota window is full (`10000` bp) and its reset is still pending,
matching `ranking.rs::window_limited`. -/
def windowLimited (w : QuotaWindow) (observed now : Nat) : Bool :=
  (w.used.val == bpFull) &&
  decide (observed ≤ now) &&
  match w.resetsAtSecs with
  | none => decide (now - observed ≤ freshWindowSecs)
  | some reset => decide (now < reset)

private def groupLimited (o t : Nat) (g : QuotaGroup) : Bool :=
  g.1.any (windowLimited · o t) || g.2.any (windowLimited · o t)

/-- An Antigravity summary may describe only the most constrained pool.
All its named pools must be blocked before the account is unavailable. -/
def accountLimited (acc : AccountEntry) (nowSecs : Nat) : Bool :=
  let limited := groupLimited acc.observedAtSecs nowSecs
  match acc.provider, acc.groups with
  | .Antigravity, g :: gs => limited g && gs.all limited
  | _, _ => limited (acc.fiveHour, acc.weekly)

-- Keep exclusive ends in Nat. A reset at the last u64 second and a window
-- still full at that second must remain distinguishable until we report it.
private def windowEnd (o : Nat) : Option QuotaWindow → Nat
  | none => 0
  | some w => if w.used.val == bpFull then w.resetsAtSecs.getD (o + freshWindowSecs + 1) else 0

private def groupEnd (o : Nat) (g : QuotaGroup) : Nat :=
  max (windowEnd o g.1) (windowEnd o g.2)

private def groupsEnd (o : Nat) (first : QuotaGroup) : List QuotaGroup → Nat
  | [] => groupEnd o first
  | g :: gs => min (groupEnd o g) (groupsEnd o first gs)

/-- One fixed reading leaves only the clock as a query input. -/
def meterEnd (a : AccountEntry) : Nat :=
  match a.provider, a.groups with
  | .Antigravity, g :: gs => groupsEnd a.observedAtSecs g gs
  | _, _ => groupEnd a.observedAtSecs (a.fiveHour, a.weekly)

private theorem window_interval (o t : Nat) (w : Option QuotaWindow) :
    w.any (windowLimited · o t) = true ↔ o ≤ t ∧ t < windowEnd o w := by
  cases w with
  | none => simp [windowEnd]
  | some q =>
    cases h : q.resetsAtSecs <;> by_cases u : q.used.val = bpFull <;>
      simp [windowLimited, windowEnd, h, u] <;> omega

private theorem group_interval (o t : Nat) (g : QuotaGroup) :
    groupLimited o t g = true ↔ o ≤ t ∧ t < groupEnd o g := by
  rw [groupLimited, Bool.or_eq_true, window_interval, window_interval, groupEnd]
  omega

private theorem groups_interval (o t : Nat) (first : QuotaGroup) (gs : List QuotaGroup) :
    (groupLimited o t first && gs.all (groupLimited o t)) = true ↔
      o ≤ t ∧ t < groupsEnd o first gs := by
  induction gs with
  | nil => simp [groupsEnd, group_interval]
  | cons g gs ih =>
    rw [List.all_cons, Bool.and_left_comm, Bool.and_eq_true, group_interval, ih, groupsEnd]
    omega

theorem meter_interval (a : AccountEntry) (t : Nat) :
    accountLimited a t = true ↔ a.observedAtSecs ≤ t ∧ t < meterEnd a := by
  unfold accountLimited meterEnd
  cases a.provider <;> cases a.groups <;> first | apply group_interval | apply groups_interval

/-- When blocked, the reported deadline is the first clear second or the
last representable timestamp. The latter can itself still be blocked. -/
theorem meter_deadline_iff (a : AccountEntry) (t d : Nat)
    (fit : t ≤ 2 ^ 64 - 1) (blocked : accountLimited a t = true) :
    d = min (2 ^ 64 - 1) (meterEnd a) ↔
      t ≤ d ∧ d ≤ 2 ^ 64 - 1 ∧
      (∀ u, t ≤ u → u < d → accountLimited a u = true) ∧
      (d < 2 ^ 64 - 1 → accountLimited a d = false) := by
  rw [meter_interval] at blocked
  simp only [meter_interval, ← Bool.not_eq_true]
  constructor
  · intro h
    exact ⟨by omega, by omega, fun _ _ _ => by omega, fun _ => by omega⟩
  · rintro ⟨_, _, before, after⟩
    by_cases h : meterEnd a < d
    · have := before (meterEnd a) (Nat.le_of_lt blocked.2) h
      omega
    · omega

/-- Whether `acc` satisfies eligibility constraints for a lease request,
matching `ranking.rs::is_account_eligible`. -/
def isAccountEligible (acc : AccountEntry) (hostId : String)
    (exclude : List String) (hasQueuedImages : Bool) (nowSecs : Nat) : Bool :=
  acc.ready &&
  !accountLimited acc nowSecs &&
  !(exclude.contains acc.id) &&
  (match acc.pinnedHost with | none => true | some p => p == hostId) &&
  !(hasQueuedImages && !acc.supportsImages)

/-- Whether `acc` may accept an additional `Frontier` session under `policy`,
matching `ranking.rs::can_use_frontier`. -/
def canUseFrontier (s : PoolState) (acc : AccountEntry) (policy : RoutingPolicy) : Bool :=
  decide (activeFrontier s acc.id < policy.frontierSessionsPerAccount) &&
  match acc.weekly with
  | none => true
  | some w => decide (w.used.val < bpEightyPercent)

/-- Selects fallback tier for a cross-provider account,
matching `ranking.rs::select_cross_provider_tier`. -/
def selectCrossProviderTier (s : PoolState) (acc : AccountEntry)
    (requestedTier : ModelTier) (policy : RoutingPolicy) : ModelTier :=
  if requestedTier == .Frontier && canUseFrontier s acc policy then
    .Frontier
  else if acc.provider == .Antigravity then
    .Hydrogen
  else
    .Standard

/-- Computes `RankKey` for an enrolled account in `PoolState` at `nowSecs`. -/
def accountRankKey (s : PoolState) (acc : AccountEntry) (nowSecs : Nat) : RankKey :=
  computeRankKey acc.fiveHour acc.weekly nowSecs (activeSessions s acc.id) acc.id

/-- Ranks enrolled accounts from best to worst using the verified `rankLeBool` order. -/
def rankAccounts (s : PoolState) (nowSecs : Nat) : List AccountEntry :=
  s.accounts.mergeSort fun a b =>
    rankLeBool (accountRankKey s a nowSecs) (accountRankKey s b nowSecs)

/-- Inserts or updates an account record in deterministic `AccountId` order. -/
def upsertAccount (s : PoolState) (acc : AccountEntry) : PoolState :=
  let others := s.accounts.filter fun a => a.id != acc.id
  let sorted := (acc :: others).mergeSort fun a b => compare a.id b.id != .gt
  { s with accounts := sorted }

/-- Saturating deadline for the Rust ledger's unsigned 64-bit seconds.
The allocator still uses naturals. Differential traces start at token 1
and stop before Rust's checked token increment could fail. -/
def leaseDeadline (nowSecs ttlSecs : Nat) : Nat :=
  Nat.min (2 ^ 64 - 1) (nowSecs + ttlSecs)

/-- Acquire a new lease on a chosen account, issuing `s.nextToken` and incrementing `nextToken`. -/
def acquire (s : PoolState) (sessionId hostId accountId : String)
    (tier : ModelTier) (nowSecs ttlSecs : Nat)
    (provider : ProviderKind := .Claude) : PoolState × Lease :=
  let lease : Lease :=
    { token := s.nextToken
      sessionId := sessionId
      hostId := hostId
      accountId := accountId
      provider := provider
      tier := tier
      acquiredAtSecs := nowSecs
      expiresAtSecs := leaseDeadline nowSecs ttlSecs }
  ({ s with leases := lease :: s.leases, nextToken := s.nextToken + 1 }, lease)

/-- Three-pass candidate selection matching `PoolLedger::acquire`:
1. Same provider, requested tier (requiring `canUseFrontier` when `Frontier`).
2. Same provider model fallback (`Frontier -> Standard`) when allowed.
3. Cross-provider fallback (`selectCrossProviderTier`) when allowed. -/
def selectCandidate (s : PoolState) (ranked : List AccountEntry)
    (req : AcquireRequest) (effPolicy : RoutingPolicy) (nowSecs : Nat) :
    Option (AccountEntry × ModelTier) :=
  let pass1 := ranked.find? fun acc =>
    acc.provider == req.provider &&
    isAccountEligible acc req.hostId req.excludeAccounts req.hasQueuedImages nowSecs &&
    (req.tier != .Frontier || canUseFrontier s acc effPolicy)
  match pass1 with
  | some acc => some (acc, req.tier)
  | none =>
    let pass2 : Option (AccountEntry × ModelTier) :=
      if effPolicy.allowModelFallback && req.tier == .Frontier then
        (ranked.find? fun acc =>
          acc.provider == req.provider &&
          isAccountEligible acc req.hostId req.excludeAccounts req.hasQueuedImages nowSecs).map
          fun acc => (acc, .Standard)
      else
        none
    match pass2 with
    | some pair => some pair
    | none =>
      if effPolicy.allowCrossProvider then
        (ranked.find? fun acc =>
          acc.provider != req.provider &&
          isAccountEligible acc req.hostId req.excludeAccounts req.hasQueuedImages nowSecs).map
          fun acc => (acc, selectCrossProviderTier s acc req.tier effPolicy)
      else
        none

/-- Full ranked pool acquisition matching `PoolLedger::acquire`. -/
def acquirePool (s : PoolState) (req : AcquireRequest)
    (nowSecs : Nat) (policy : RoutingPolicy) : PoolState × Option Lease :=
  let effPolicy : RoutingPolicy :=
    { allowModelFallback := policy.allowModelFallback && req.allowModelFallback
      allowCrossProvider := policy.allowCrossProvider && req.allowCrossProvider
      frontierSessionsPerAccount := policy.frontierSessionsPerAccount }
  let ranked := rankAccounts s nowSecs
  match selectCandidate s ranked req effPolicy nowSecs with
  | none => (s, none)
  | some (acc, tier) =>
    let (s', lease) :=
      acquire s req.sessionId req.hostId acc.id tier nowSecs req.ttlSecs acc.provider
    (s', some lease)

/-- Renews a live, unexpired lease (`nowSecs < expiresAtSecs`), matching `PoolLedger::renew`. -/
def renew (s : PoolState) (token nowSecs ttlSecs : Nat) : PoolState × Bool :=
  match s.leases.find? (fun l => l.token == token) with
  | none => (s, false)
  | some l =>
    if decide (nowSecs < l.expiresAtSecs) then
      let leases' := s.leases.map fun cur =>
        if cur.token == token then { cur with expiresAtSecs := leaseDeadline nowSecs ttlSecs } else cur
      ({ s with leases := leases' }, true)
    else
      (s, false)

/-- Release a lease by its fencing token. Unknown or stale tokens are a no-op. -/
def release (s : PoolState) (token : Nat) : PoolState :=
  { s with leases := s.leases.filter fun l => l.token != token }

/-- Expire all leases whose `expiresAtSecs ≤ nowSecs`. -/
def expire (s : PoolState) (nowSecs : Nat) : PoolState :=
  { s with leases := s.leases.filter fun l => decide (nowSecs < l.expiresAtSecs) }

-- Auxiliary list lemmas

private theorem filter_sublist_length {α : Type} (ls : List α) (p q : α → Bool)
    (hImp : ∀ x, p x = true → q x = true) :
    (ls.filter p).length ≤ (ls.filter q).length := by
  induction ls with
  | nil => simp
  | cons hd tl ih =>
    by_cases hp : p hd = true
    · have hq : q hd = true := hImp hd hp
      simp only [List.filter_cons, hp, hq, ↓reduceIte, List.length_cons]
      exact Nat.succ_le_succ ih
    · by_cases hq : q hd = true
      · simp only [List.filter_cons, hp, hq, Bool.false_eq_true, ↓reduceIte, List.length_cons]
        exact Nat.le_succ_of_le ih
      · simp only [List.filter_cons, hp, hq, Bool.false_eq_true, ↓reduceIte]
        exact ih

private theorem filter_filter_le {α : Type} (ls : List α) (p q : α → Bool) :
    ((ls.filter p).filter q).length ≤ (ls.filter q).length := by
  induction ls with
  | nil => simp
  | cons hd tl ih =>
    by_cases hp : p hd = true
    · by_cases hq : q hd = true
      · simp only [List.filter_cons, hp, hq, ↓reduceIte, List.length_cons]
        exact Nat.succ_le_succ ih
      · simp only [List.filter_cons, hp, hq, Bool.false_eq_true, ↓reduceIte]
        exact ih
    · by_cases hq : q hd = true
      · simp only [List.filter_cons, hp, hq, Bool.false_eq_true, ↓reduceIte, List.length_cons]
        exact Nat.le_succ_of_le ih
      · simp only [List.filter_cons, hp, hq, Bool.false_eq_true, ↓reduceIte]
        exact ih

private theorem map_nodup_filter {ls : List Lease} (p : Lease → Bool)
    (hUniq : (ls.map Lease.token).Nodup) :
    ((ls.filter p).map Lease.token).Nodup := by
  induction ls with
  | nil => simp
  | cons hd tl ih =>
    simp only [List.map_cons, List.nodup_cons] at hUniq
    rcases hUniq with ⟨hNotMem, hTl⟩
    by_cases hp : p hd = true
    · simp only [List.filter_cons, hp, ↓reduceIte, List.map_cons, List.nodup_cons]
      refine ⟨?_, ih hTl⟩
      intro hMem
      rcases List.mem_map.mp hMem with ⟨l, hl, hEq⟩
      apply hNotMem
      rw [← hEq]
      exact List.mem_map_of_mem (List.mem_filter.mp hl).1
    · simp only [List.filter_cons, hp, Bool.false_eq_true, ↓reduceIte]
      exact ih hTl

private theorem filter_neq_length_of_mem_nodup {ls : List Lease} {tok : Nat}
    (hNodup : (ls.map Lease.token).Nodup)
    (hMem : ∃ l ∈ ls, l.token = tok) :
    (ls.filter fun l => l.token != tok).length + 1 = ls.length := by
  induction ls with
  | nil =>
    rcases hMem with ⟨_, h, _⟩
    cases h
  | cons hd tl ih =>
    simp only [List.map_cons, List.nodup_cons] at hNodup
    rcases hNodup with ⟨hNotMem, hTlNodup⟩
    by_cases hEq : hd.token = tok
    · have hNoneInTl : ∀ l ∈ tl, (l.token != tok) = true := by
        intro l hl
        have hNe : l.token ≠ tok := by
          intro heq
          apply hNotMem
          rw [hEq, ← heq]
          exact List.mem_map_of_mem hl
        simp [bne, hNe]
      have hFilterTl : (tl.filter fun l => l.token != tok) = tl :=
        List.filter_eq_self.mpr hNoneInTl
      simp [hEq, hFilterTl]
    · have hMemTl : ∃ l ∈ tl, l.token = tok := by
        rcases hMem with ⟨l, hl, hltok⟩
        rcases List.mem_cons.mp hl with rfl | hl'
        · exact absurd hltok hEq
        · exact ⟨l, hl', hltok⟩
      have hStep := ih hTlNodup hMemTl
      have hBne : (hd.token != tok) = true := by simp [bne, hEq]
      simp [hBne]
      omega

private theorem filter_neq_eq_self_of_not_mem {ls : List Lease} {tok : Nat}
    (hNone : ∀ l ∈ ls, l.token ≠ tok) :
    (ls.filter fun l => l.token != tok) = ls := by
  apply List.filter_eq_self.mpr
  intro l hl
  simp [bne, hNone l hl]

/-- `emptyPoolState` satisfies all pool fencing, uniqueness, and frontier cap invariants. -/
theorem emptyPoolState_invariants :
    allTokensBelowNext emptyPoolState ∧
    tokensUnique emptyPoolState ∧
    ∀ accountId cap, frontierCap emptyPoolState accountId cap := by
  refine ⟨?_, ?_, ?_⟩
  · intro l hl; cases hl
  · simp [tokensUnique, emptyPoolState]
  · intro accountId cap
    simp [frontierCap, activeFrontier, emptyPoolState]

/-- Active frontier session count never exceeds total active session count for any account. -/
theorem activeFrontier_le_activeSessions (s : PoolState) (accountId : String) :
    activeFrontier s accountId ≤ activeSessions s accountId := by
  apply filter_sublist_length
  intro l h
  simp only [Bool.and_eq_true] at h
  exact h.1

/-- `acquire` strictly increases `nextToken`, assigns `s.nextToken` to the new lease,
and preserves `allTokensBelowNext`. -/
theorem acquire_preserves_fencing_monotonic
    (s : PoolState) (sessionId hostId accountId : String)
    (tier : ModelTier) (nowSecs ttlSecs : Nat)
    (provider : ProviderKind := .Claude)
    (hInv : allTokensBelowNext s) :
    let res := acquire s sessionId hostId accountId tier nowSecs ttlSecs provider
    s.nextToken < res.1.nextToken ∧
    res.2.token = s.nextToken ∧
    allTokensBelowNext res.1 := by
  refine ⟨Nat.lt_succ_self s.nextToken, rfl, ?_⟩
  intro l hl
  simp only [acquire, List.mem_cons] at hl
  rcases hl with rfl | hl'
  · exact Nat.lt_succ_self s.nextToken
  · exact Nat.lt_trans (hInv l hl') (Nat.lt_succ_self s.nextToken)

/-- `acquire` preserves pairwise uniqueness of live lease tokens. -/
theorem acquire_preserves_tokensUnique
    (s : PoolState) (sessionId hostId accountId : String)
    (tier : ModelTier) (nowSecs ttlSecs : Nat)
    (provider : ProviderKind := .Claude)
    (hInv : allTokensBelowNext s) (hUniq : tokensUnique s) :
    tokensUnique (acquire s sessionId hostId accountId tier nowSecs ttlSecs provider).1 := by
  simp only [tokensUnique, acquire, List.map_cons, List.nodup_cons]
  refine ⟨?_, hUniq⟩
  intro hMem
  rcases List.mem_map.mp hMem with ⟨l, hl, hEq⟩
  have hLt := hInv l hl
  rw [hEq] at hLt
  exact Nat.lt_irrefl _ hLt

/-- Acquiring a `Frontier` lease when `activeFrontier s accountId < cap` preserves
`frontierCap s' accountId cap`. -/
theorem frontier_cap_preserved
    (s : PoolState) (sessionId hostId accountId : String)
    (nowSecs ttlSecs cap : Nat)
    (provider : ProviderKind := .Claude)
    (hBelowCap : activeFrontier s accountId < cap) :
    let res := acquire s sessionId hostId accountId ModelTier.Frontier nowSecs ttlSecs provider
    frontierCap res.1 accountId cap := by
  simp only [frontierCap, activeFrontier, acquire, List.filter_cons, beq_self_eq_true,
    Bool.and_self]
  exact hBelowCap

private theorem acquire_frontier_cap_any_account
    (s : PoolState) (sessionId hostId targetId checkId : String)
    (tier : ModelTier) (nowSecs ttlSecs cap : Nat) (provider : ProviderKind)
    (hPrior : frontierCap s checkId cap)
    (hAllowed : tier = .Frontier → activeFrontier s targetId < cap) :
    frontierCap
      (acquire s sessionId hostId targetId tier nowSecs ttlSecs provider).1
      checkId cap := by
  unfold frontierCap activeFrontier at hPrior ⊢
  unfold acquire
  simp only [List.filter_cons]
  by_cases hId : (targetId == checkId) = true
  · have hEqId : targetId = checkId := eq_of_beq hId
    subst hEqId
    by_cases hTier : (tier == ModelTier.Frontier) = true
    · have hEqTier : tier = .Frontier := eq_of_beq hTier
      have hLt : activeFrontier s targetId < cap := hAllowed hEqTier
      simp only [hId, hTier, Bool.and_self, ↓reduceIte, List.length_cons]
      exact hLt
    · simp only [hId, hTier, Bool.and_false, Bool.false_eq_true, ↓reduceIte]
      exact hPrior
  · simp only [hId, Bool.false_and, Bool.false_eq_true, ↓reduceIte]
    exact hPrior

private theorem canUseFrontier_implies_lt
    (s : PoolState) (acc : AccountEntry) (policy : RoutingPolicy)
    (h : canUseFrontier s acc policy = true) :
    activeFrontier s acc.id < policy.frontierSessionsPerAccount := by
  unfold canUseFrontier at h
  simp only [Bool.and_eq_true, decide_eq_true_eq] at h
  exact h.1

private theorem selectCrossProviderTier_frontier_guarded
    (s : PoolState) (acc : AccountEntry) (requestedTier : ModelTier)
    (effPolicy : RoutingPolicy)
    (hCross : selectCrossProviderTier s acc requestedTier effPolicy = .Frontier) :
    activeFrontier s acc.id < effPolicy.frontierSessionsPerAccount := by
  unfold selectCrossProviderTier at hCross
  by_cases hC1 : (requestedTier == .Frontier && canUseFrontier s acc effPolicy) = true
  · simp only [Bool.and_eq_true] at hC1
    exact canUseFrontier_implies_lt s acc effPolicy hC1.2
  · simp only [hC1, Bool.false_eq_true, ↓reduceIte] at hCross
    by_cases hAgy : (acc.provider == .Antigravity) = true
    · simp only [hAgy, ↓reduceIte] at hCross; cases hCross
    · simp only [hAgy, Bool.false_eq_true, ↓reduceIte] at hCross; cases hCross

private theorem selectCandidate_frontier_guarded
    (s : PoolState) (ranked : List AccountEntry) (req : AcquireRequest)
    (effPolicy : RoutingPolicy) (nowSecs : Nat)
    (acc : AccountEntry) (tier : ModelTier)
    (hSel : selectCandidate s ranked req effPolicy nowSecs = some (acc, tier))
    (hFr : tier = .Frontier) :
    activeFrontier s acc.id < effPolicy.frontierSessionsPerAccount := by
  unfold selectCandidate at hSel
  cases hP1 : ranked.find? (fun a =>
      a.provider == req.provider &&
      isAccountEligible a req.hostId req.excludeAccounts req.hasQueuedImages nowSecs &&
      (req.tier != .Frontier || canUseFrontier s a effPolicy)) with
  | some a1 =>
    rw [hP1] at hSel
    simp only [Option.some.injEq, Prod.mk.injEq] at hSel
    rcases hSel with ⟨hAcc, hReqTier⟩
    have hPred := (List.find?_eq_some_iff_append.mp hP1).1
    simp only [Bool.and_eq_true, Bool.or_eq_true] at hPred
    rcases hPred.2 with hNotFr | hCan
    · rw [hReqTier, hFr] at hNotFr
      simp at hNotFr
    · rw [← hAcc]
      exact canUseFrontier_implies_lt s a1 effPolicy hCan
  | none =>
    rw [hP1] at hSel
    simp only at hSel
    by_cases hCond2 : (effPolicy.allowModelFallback && req.tier == .Frontier) = true
    · simp only [hCond2, ↓reduceIte] at hSel
      cases hFind2 : ranked.find? (fun a =>
          a.provider == req.provider &&
          isAccountEligible a req.hostId req.excludeAccounts req.hasQueuedImages nowSecs) with
      | some a2 =>
        rw [hFind2] at hSel
        simp only [Option.map_some, Option.some.injEq, Prod.mk.injEq] at hSel
        rcases hSel with ⟨_, hStd⟩
        rw [hFr] at hStd
        cases hStd
      | none =>
        rw [hFind2] at hSel
        simp only [Option.map_none] at hSel
        by_cases hCond3 : effPolicy.allowCrossProvider = true
        · simp only [hCond3, ↓reduceIte, Option.map_eq_some_iff] at hSel
          rcases hSel with ⟨a3, _, hPair⟩
          rcases Prod.mk.inj hPair with ⟨hAcc, hCross⟩
          rw [← hAcc]
          rw [hFr] at hCross
          exact selectCrossProviderTier_frontier_guarded s a3 req.tier effPolicy hCross
        · simp only [hCond3, Bool.false_eq_true, ↓reduceIte] at hSel
          cases hSel
    · simp only [hCond2, Bool.false_eq_true, ↓reduceIte] at hSel
      by_cases hCond3 : effPolicy.allowCrossProvider = true
      · simp only [hCond3, ↓reduceIte, Option.map_eq_some_iff] at hSel
        rcases hSel with ⟨a3, _, hPair⟩
        rcases Prod.mk.inj hPair with ⟨hAcc, hCross⟩
        rw [← hAcc]
        rw [hFr] at hCross
        exact selectCrossProviderTier_frontier_guarded s a3 req.tier effPolicy hCross
      · simp only [hCond3, Bool.false_eq_true, ↓reduceIte] at hSel
        cases hSel

/-- End-to-end invariant theorem for `acquirePool`: across all three routing passes
(same-provider direct, same-provider `Frontier -> Standard` fallback, and cross-provider
fallback), `acquirePool` preserves monotonic fencing tokens, token uniqueness, and
every account's frontier session cap. -/
theorem acquirePool_preserves_invariants
    (s : PoolState) (req : AcquireRequest) (nowSecs : Nat) (policy : RoutingPolicy)
    (hBelow : allTokensBelowNext s)
    (hUniq : tokensUnique s)
    (hCaps : ∀ id, frontierCap s id policy.frontierSessionsPerAccount) :
    let res := acquirePool s req nowSecs policy
    allTokensBelowNext res.1 ∧
    tokensUnique res.1 ∧
    (∀ id, frontierCap res.1 id policy.frontierSessionsPerAccount) := by
  dsimp only [acquirePool]
  cases hSel : selectCandidate s (rankAccounts s nowSecs) req
      { allowModelFallback := policy.allowModelFallback && req.allowModelFallback
        allowCrossProvider := policy.allowCrossProvider && req.allowCrossProvider
        frontierSessionsPerAccount := policy.frontierSessionsPerAccount } nowSecs with
  | none =>
    exact ⟨hBelow, hUniq, hCaps⟩
  | some pair =>
    rcases pair with ⟨acc, tier⟩
    dsimp only
    refine ⟨?_, ?_, ?_⟩
    · exact (acquire_preserves_fencing_monotonic s req.sessionId req.hostId acc.id
        tier nowSecs req.ttlSecs acc.provider hBelow).2.2
    · exact acquire_preserves_tokensUnique s req.sessionId req.hostId acc.id
        tier nowSecs req.ttlSecs acc.provider hBelow hUniq
    · intro checkId
      apply acquire_frontier_cap_any_account s req.sessionId req.hostId acc.id checkId
        tier nowSecs req.ttlSecs policy.frontierSessionsPerAccount acc.provider (hCaps checkId)
      intro hFr
      exact selectCandidate_frontier_guarded s (rankAccounts s nowSecs) req
        { allowModelFallback := policy.allowModelFallback && req.allowModelFallback
          allowCrossProvider := policy.allowCrossProvider && req.allowCrossProvider
          frontierSessionsPerAccount := policy.frontierSessionsPerAccount }
        nowSecs acc tier hSel hFr

/-- `renew` preserves `allTokensBelowNext` (tokens themselves never change on renewal). -/
theorem renew_preserves_fencing_monotonic
    (s : PoolState) (token nowSecs ttlSecs : Nat) (hInv : allTokensBelowNext s) :
    allTokensBelowNext (renew s token nowSecs ttlSecs).1 := by
  unfold renew
  cases hFind : s.leases.find? (fun l => l.token == token) with
  | none => exact hInv
  | some l =>
    dsimp only
    by_cases hLive : decide (nowSecs < l.expiresAtSecs) = true
    · simp only [hLive, ↓reduceIte]
      intro cur hMem
      rcases List.mem_map.mp hMem with ⟨orig, hOrigMem, hMap⟩
      by_cases hTok : (orig.token == token) = true
      · simp only [hTok, ↓reduceIte] at hMap
        rw [← hMap]
        exact hInv orig hOrigMem
      · simp only [hTok, Bool.false_eq_true, ↓reduceIte] at hMap
        rw [← hMap]
        exact hInv orig hOrigMem
    · simp only [hLive, Bool.false_eq_true, ↓reduceIte]
      exact hInv

private theorem renew_map_tokens (ls : List Lease) (token newExp : Nat) :
    (ls.map fun cur =>
      if cur.token == token then { cur with expiresAtSecs := newExp } else cur).map Lease.token =
    ls.map Lease.token := by
  induction ls with
  | nil => rfl
  | cons hd tl ih =>
    simp only [List.map_cons, ih, List.cons.injEq, and_true]
    by_cases h : (hd.token == token) = true <;> simp [h]

/-- `renew` preserves pairwise uniqueness of live lease tokens. -/
theorem renew_preserves_tokensUnique
    (s : PoolState) (token nowSecs ttlSecs : Nat) (hUniq : tokensUnique s) :
    tokensUnique (renew s token nowSecs ttlSecs).1 := by
  unfold renew
  cases hFind : s.leases.find? (fun l => l.token == token) with
  | none => exact hUniq
  | some l =>
    dsimp only
    by_cases hLive : decide (nowSecs < l.expiresAtSecs) = true
    · simp only [hLive, ↓reduceIte, tokensUnique]
      rw [renew_map_tokens]
      exact hUniq
    · simp only [hLive, Bool.false_eq_true, ↓reduceIte]
      exact hUniq

private theorem renew_filter_frontier_len (ls : List Lease) (token newExp : Nat)
    (accountId : String) :
    ((ls.map fun cur =>
        if cur.token == token then { cur with expiresAtSecs := newExp } else cur).filter
      fun l => l.accountId == accountId && l.tier == ModelTier.Frontier).length =
    (ls.filter fun l => l.accountId == accountId && l.tier == ModelTier.Frontier).length := by
  induction ls with
  | nil => rfl
  | cons hd tl ih =>
    simp only [List.map_cons]
    by_cases hTok : (hd.token == token) = true
    · simp only [hTok, ↓reduceIte, List.filter_cons]
      by_cases hPred : (hd.accountId == accountId && hd.tier == ModelTier.Frontier) = true <;>
        simp only [hPred, ↓reduceIte, Bool.false_eq_true, List.length_cons, ih]
    · simp only [hTok, Bool.false_eq_true, ↓reduceIte, List.filter_cons]
      by_cases hPred : (hd.accountId == accountId && hd.tier == ModelTier.Frontier) = true <;>
        simp only [hPred, ↓reduceIte, Bool.false_eq_true, List.length_cons, ih]

/-- `renew` leaves `activeFrontier` unchanged and therefore preserves `frontierCap`. -/
theorem renew_preserves_frontier_cap
    (s : PoolState) (accountId : String) (token nowSecs ttlSecs cap : Nat)
    (hCap : frontierCap s accountId cap) :
    frontierCap (renew s token nowSecs ttlSecs).1 accountId cap := by
  unfold renew
  cases hFind : s.leases.find? (fun l => l.token == token) with
  | none => exact hCap
  | some l =>
    dsimp only
    by_cases hLive : decide (nowSecs < l.expiresAtSecs) = true
    · simp only [hLive, ↓reduceIte, frontierCap, activeFrontier]
      rw [renew_filter_frontier_len]
      exact hCap
    · simp only [hLive, Bool.false_eq_true, ↓reduceIte]
      exact hCap

/-- Renewing an expired lease (`expiresAtSecs ≤ nowSecs`) fails without mutating `PoolState`. -/
theorem renew_rejects_expired
    (s : PoolState) (token nowSecs ttlSecs : Nat) (l : Lease)
    (hFind : s.leases.find? (fun cur => cur.token == token) = some l)
    (hExpired : l.expiresAtSecs ≤ nowSecs) :
    renew s token nowSecs ttlSecs = (s, false) := by
  unfold renew
  rw [hFind]
  have hNotLt : decide (nowSecs < l.expiresAtSecs) = false :=
    decide_eq_false (Nat.not_lt.mpr hExpired)
  simp [hNotLt]

/-- Releasing a live lease decrements live lease count by 1; releasing an
unknown or stale token is a no-op (idempotent). -/
theorem release_conserves_count (s : PoolState) (tok : Nat) (hUniq : tokensUnique s) :
    ((∃ l ∈ s.leases, l.token = tok) → (release s tok).leases.length + 1 = s.leases.length) ∧
    ((∀ l ∈ s.leases, l.token ≠ tok) → release s tok = s) := by
  constructor
  · intro hLive
    exact filter_neq_length_of_mem_nodup hUniq hLive
  · intro hStale
    cases s with
    | mk accounts leases nextToken =>
      simp only [release]
      congr 1
      exact filter_neq_eq_self_of_not_mem hStale

/-- `release` preserves monotonic fencing tokens (`allTokensBelowNext`). -/
theorem release_preserves_fencing_monotonic
    (s : PoolState) (token : Nat) (hInv : allTokensBelowNext s) :
    allTokensBelowNext (release s token) := by
  intro l hl
  exact hInv l (List.mem_filter.mp hl).1

/-- `release` preserves pairwise uniqueness of live lease tokens. -/
theorem release_preserves_tokensUnique
    (s : PoolState) (token : Nat) (hUniq : tokensUnique s) :
    tokensUnique (release s token) :=
  map_nodup_filter _ hUniq

/-- `release` never increases active frontier count, preserving `frontierCap`. -/
theorem release_preserves_frontier_cap
    (s : PoolState) (accountId : String) (token cap : Nat)
    (hCap : frontierCap s accountId cap) :
    frontierCap (release s token) accountId cap := by
  simp only [frontierCap, activeFrontier, release] at hCap ⊢
  exact Nat.le_trans (filter_filter_le s.leases _ _) hCap

/-- `expire` preserves monotonic fencing tokens (`allTokensBelowNext`). -/
theorem expire_preserves_fencing_monotonic
    (s : PoolState) (nowSecs : Nat) (hInv : allTokensBelowNext s) :
    allTokensBelowNext (expire s nowSecs) := by
  intro l hl
  exact hInv l (List.mem_filter.mp hl).1

/-- `expire` preserves pairwise uniqueness of live lease tokens. -/
theorem expire_preserves_tokensUnique
    (s : PoolState) (nowSecs : Nat) (hUniq : tokensUnique s) :
    tokensUnique (expire s nowSecs) :=
  map_nodup_filter _ hUniq

/-- `expire` never increases the active frontier count, preserving `frontierCap`. -/
theorem expire_preserves_frontier_cap
    (s : PoolState) (accountId : String) (nowSecs cap : Nat)
    (hCap : frontierCap s accountId cap) :
    frontierCap (expire s nowSecs) accountId cap := by
  simp only [frontierCap, activeFrontier, expire] at hCap ⊢
  exact Nat.le_trans (filter_filter_le s.leases _ _) hCap

end VaporProofs
