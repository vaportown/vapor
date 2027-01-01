import VaporProofs.Ranking

/-!
# Vapor Pool Lease & Fencing Formalization

Formalizes `PoolState` (`accounts`, `leases`, `nextToken`), the choice of a login for a
session (`selectCandidate`, `acquirePool`), what work leaves for mission managers
(`leavesReserve`), direct lease issuance (`acquire`), TTL renewal (`renew`), release
(`release`), and expiry (`expire`), matching `crates/vapor-core/src/lease.rs` and the
reserve in `crates/vapor-core/src/ranking.rs`.

Proves monotonic fencing tokens, token uniqueness, exact session counts for each account,
lease count conservation and idempotency on release, and renewal safety. A session gets
the first login in order among those that can take it, on the tier it asked for, and
waits only when none can.
-/

namespace VaporProofs

/-- Provider harness kind matching `vapor_proto::ProviderKind`. -/
inductive ProviderKind where
  | Claude
  | Codex
  | Antigravity
  | Grok
deriving DecidableEq, Repr

/-- Logical model tier for a leased session matching `vapor_proto::ModelTier`. -/
inductive ModelTier where
  | Frontier
  | Standard
  | Hydrogen
deriving DecidableEq, Repr

/-- Shared login state or a private profile, after decoding the record's facets. -/
inductive SlotState where
  | Active
  | Parked
  | Switching
  | Profile
  | InvalidProfile
deriving DecidableEq, Repr

/-- The five-hour and weekly windows of one quota pool. -/
abbrev QuotaGroup := Option QuotaWindow × Option QuotaWindow

/-- Enrolled account summary in the pool state. -/
structure AccountEntry where
  id             : String
  provider       : ProviderKind := .Claude
  ready          : Bool := true
  slot           : Option SlotState := none
  pinnedHost     : Option String := none
  origin         : Option String := none
  agyDefault     : Bool := false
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

/-- Routing policy: whether a session may move to another provider. -/
structure RoutingPolicy where
  allowCrossProvider : Bool := true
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
  (match acc.slot with
   | some .Profile =>
     acc.provider == .Antigravity && acc.origin == some hostId && acc.pinnedHost == some hostId
   | some .Active | none => true
   | _ => false) &&
  !(exclude.contains acc.id) &&
  (match acc.pinnedHost with | none => true | some p => p == hostId) &&
  !(hasQueuedImages && !acc.supportsImages)

/-- What work leaves for mission managers in the last login with room: a tenth, matching
`ranking.rs::RESERVE`. -/
def reserveBps : Nat := 1000

/-- The reserve of a login ends this long before its reset, which would waste it, matching
`ranking.rs::RESERVE_ENDS_SECS`. -/
def reserveEndsSecs : Nat := 3600

/-- What is left in a window at `atSecs`. A window that resets by then says nothing. -/
def windowLeft (atSecs : Nat) : Option QuotaWindow → Option Nat
  | none => none
  | some w =>
    match w.resetsAtSecs with
    | none => some w.used.remaining
    | some reset => if atSecs < reset then some w.used.remaining else none

/-- What is left in the tighter of an account's shared windows, matching
`ranking.rs::left_at`. -/
def leftAt (acc : AccountEntry) (atSecs : Nat) : Option Nat :=
  match windowLeft atSecs acc.fiveHour, windowLeft atSecs acc.weekly with
  | some five, some week => some (min five week)
  | some five, none => some five
  | none, week => week

/-- Whether an account holds the reserve: signed in, with at least a tenth left, matching
`ranking.rs::reserve_holders`. -/
def holdsReserve (acc : AccountEntry) (nowSecs : Nat) : Bool :=
  acc.ready && (leftAt acc nowSecs).any fun left => decide (reserveBps ≤ left)

/-- Whether work may use an account, matching `ranking.rs::leaves_reserve`: more than a
tenth is left, the account resets within the hour, or another account holds the reserve. -/
def leavesReserve (s : PoolState) (acc : AccountEntry) (nowSecs : Nat) : Bool :=
  ((leftAt acc (nowSecs + reserveEndsSecs)).all fun left => decide (reserveBps < left)) ||
  s.accounts.any fun other => other.id != acc.id && holdsReserve other nowSecs

/-- Whether `acc` can take the session of `req`. With `reserve` on, which is while a mission
is active, it also has to leave the reserve. -/
def mayServe (s : PoolState) (req : AcquireRequest) (reserve : Bool) (nowSecs : Nat)
    (acc : AccountEntry) : Bool :=
  isAccountEligible acc req.hostId req.excludeAccounts req.hasQueuedImages nowSecs &&
  (!reserve || leavesReserve s acc nowSecs)

/-- Computes `RankKey` for an enrolled account at `nowSecs`. -/
def accountRankKey (acc : AccountEntry) (nowSecs : Nat) : RankKey :=
  computeRankKey acc.fiveHour acc.weekly nowSecs acc.id

/-- Ranks enrolled accounts from first to last using the verified `rankLeBool` order. -/
def rankAccounts (s : PoolState) (nowSecs : Nat) : List AccountEntry :=
  s.accounts.mergeSort fun a b =>
    rankLeBool (accountRankKey a nowSecs) (accountRankKey b nowSecs)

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

/-- The first account in the order. -/
def firstInOrder (nowSecs : Nat) : List AccountEntry → Option AccountEntry
  | [] => none
  | a :: rest =>
    match firstInOrder nowSecs rest with
    | none => some a
    | some b =>
      if rankLeBool (accountRankKey a nowSecs) (accountRankKey b nowSecs) then some a else some b

/-- Only new Antigravity sessions prefer a default over a login with an earlier reset. -/
def preferred (s : PoolState) (req : AcquireRequest) (now : Nat) (acc : AccountEntry) : Bool :=
  req.provider == .Antigravity && acc.provider == .Antigravity && acc.agyDefault &&
    !s.leases.any (fun l => l.sessionId == req.sessionId && decide (now < l.expiresAtSecs))

/-- Within either group the ordinary ranking order applies, including all other clients. -/
def leaseLe (s : PoolState) (req : AcquireRequest) (now : Nat) (a b : AccountEntry) : Prop :=
  (preferred s req now b = true → preferred s req now a = true) ∧
  (preferred s req now a = preferred s req now b →
    rankLe (accountRankKey a now) (accountRankKey b now))

def firstForSession (s : PoolState) (req : AcquireRequest) (now : Nat)
    (accounts : List AccountEntry) : Option AccountEntry :=
  match firstInOrder now (accounts.filter (preferred s req now)) with
  | some acc => some acc
  | none => firstInOrder now accounts

/-- The accounts that can take the session: with `own`, those of the provider it asked for,
and otherwise those of the others. -/
def candidates (s : PoolState) (req : AcquireRequest) (reserve : Bool) (nowSecs : Nat)
    (own : Bool) : List AccountEntry :=
  s.accounts.filter fun acc =>
    ((acc.provider == req.provider) == own) && mayServe s req reserve nowSecs acc

/-- The account a session gets, matching `PoolLedger::acquire_with_selection`: the first in
the order of its own provider, or, where allowed, the first of another provider. -/
def selectCandidate (s : PoolState) (req : AcquireRequest) (policy : RoutingPolicy)
    (reserve : Bool) (nowSecs : Nat) : Option AccountEntry :=
  match firstForSession s req nowSecs (candidates s req reserve nowSecs true) with
  | some acc => some acc
  | none =>
    if policy.allowCrossProvider && req.allowCrossProvider then
      firstForSession s req nowSecs (candidates s req reserve nowSecs false)
    else
      none

/-- Pool acquisition matching `PoolLedger::acquire_with_selection`. The lease keeps the
tier that the session asked for. -/
def acquirePool (s : PoolState) (req : AcquireRequest) (nowSecs : Nat)
    (policy : RoutingPolicy) (reserve : Bool) : PoolState × Option Lease :=
  match selectCandidate s req policy reserve nowSecs with
  | none => (s, none)
  | some acc =>
    let issued :=
      acquire s req.sessionId req.hostId acc.id req.tier nowSecs req.ttlSecs acc.provider
    (issued.1, some issued.2)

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

/-- `emptyPoolState` satisfies the fencing invariants and counts no sessions. -/
theorem emptyPoolState_invariants :
    allTokensBelowNext emptyPoolState ∧
    tokensUnique emptyPoolState ∧
    ∀ accountId, activeSessions emptyPoolState accountId = 0 := by
  refine ⟨?_, ?_, ?_⟩
  · intro l hl; cases hl
  · simp [tokensUnique, emptyPoolState]
  · intro accountId
    simp [activeSessions, emptyPoolState]

private theorem holdsReserve_iff (acc : AccountEntry) (nowSecs : Nat) :
    holdsReserve acc nowSecs = true ↔
      acc.ready = true ∧ ∃ left, leftAt acc nowSecs = some left ∧ reserveBps ≤ left := by
  unfold holdsReserve
  cases leftAt acc nowSecs <;> simp

private theorem roomPastReserve_iff (acc : AccountEntry) (atSecs : Nat) :
    ((leftAt acc atSecs).all fun left => decide (reserveBps < left)) = true ↔
      ∀ left, leftAt acc atSecs = some left → reserveBps < left := by
  cases leftAt acc atSecs <;> simp

/-- Work may use an account exactly when more than a tenth is left for the coming hour, or
when another signed-in account has at least a tenth. -/
theorem leavesReserve_iff (s : PoolState) (acc : AccountEntry) (nowSecs : Nat) :
    leavesReserve s acc nowSecs = true ↔
      (∀ left, leftAt acc (nowSecs + reserveEndsSecs) = some left → reserveBps < left) ∨
      ∃ other ∈ s.accounts, other.id ≠ acc.id ∧ other.ready = true ∧
        ∃ left, leftAt other nowSecs = some left ∧ reserveBps ≤ left := by
  rw [leavesReserve, Bool.or_eq_true, List.any_eq_true, roomPastReserve_iff]
  constructor
  · rintro (h | ⟨other, hMem, h⟩)
    · exact Or.inl h
    · simp only [Bool.and_eq_true, holdsReserve_iff] at h
      exact Or.inr ⟨other, hMem, by simpa using h.1, h.2⟩
  · rintro (h | ⟨other, hMem, hNe, hHolds⟩)
    · exact Or.inl h
    · refine Or.inr ⟨other, hMem, ?_⟩
      simp only [Bool.and_eq_true, holdsReserve_iff]
      exact ⟨by simpa using hNe, hHolds⟩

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

/-- A lease adds one session to its own account, and one `Frontier` session when it has that
tier. The counts of every other account stay as they were. -/
theorem acquire_counts
    (s : PoolState) (sessionId hostId accountId : String)
    (tier : ModelTier) (nowSecs ttlSecs : Nat) (provider : ProviderKind) (id : String) :
    activeSessions (acquire s sessionId hostId accountId tier nowSecs ttlSecs provider).1 id =
      activeSessions s id + (if accountId = id then 1 else 0) ∧
    activeFrontier (acquire s sessionId hostId accountId tier nowSecs ttlSecs provider).1 id =
      activeFrontier s id + (if accountId = id ∧ tier = .Frontier then 1 else 0) := by
  simp only [activeSessions, activeFrontier, acquire, List.filter_cons]
  by_cases hId : accountId = id <;> by_cases hTier : tier = .Frontier <;> simp [hId, hTier]

private theorem firstInOrder_none {nowSecs : Nat} {ls : List AccountEntry}
    (h : firstInOrder nowSecs ls = none) : ls = [] := by
  cases ls with
  | nil => rfl
  | cons a rest =>
    cases hRest : firstInOrder nowSecs rest with
    | none =>
      simp only [firstInOrder, hRest] at h
      cases h
    | some b =>
      simp only [firstInOrder, hRest] at h
      split at h <;> cases h

private theorem firstInOrder_mem {nowSecs : Nat} {ls : List AccountEntry} {acc : AccountEntry}
    (h : firstInOrder nowSecs ls = some acc) : acc ∈ ls := by
  induction ls generalizing acc with
  | nil => simp [firstInOrder] at h
  | cons a rest ih =>
    cases hRest : firstInOrder nowSecs rest with
    | none =>
      simp only [firstInOrder, hRest, Option.some.injEq] at h
      exact List.mem_cons.mpr (Or.inl h.symm)
    | some b =>
      simp only [firstInOrder, hRest] at h
      split at h
      · exact List.mem_cons.mpr (Or.inl (Option.some.inj h).symm)
      · rw [← Option.some.inj h]
        exact List.mem_cons.mpr (Or.inr (ih hRest))

private theorem firstInOrder_least {nowSecs : Nat} {ls : List AccountEntry} {acc : AccountEntry}
    (h : firstInOrder nowSecs ls = some acc) :
    ∀ other ∈ ls, rankLe (accountRankKey acc nowSecs) (accountRankKey other nowSecs) := by
  induction ls generalizing acc with
  | nil => simp [firstInOrder] at h
  | cons a rest ih =>
    intro other hOther
    have hCases := List.mem_cons.mp hOther
    cases hRest : firstInOrder nowSecs rest with
    | none =>
      simp only [firstInOrder, hRest, Option.some.injEq] at h
      rw [firstInOrder_none hRest] at hCases
      rcases hCases with hIs | hIn
      · rw [← h, hIs]
        exact rankLe_refl _
      · cases hIn
    | some b =>
      by_cases hLe : rankLeBool (accountRankKey a nowSecs) (accountRankKey b nowSecs) = true
      · simp only [firstInOrder, hRest, hLe, ↓reduceIte, Option.some.injEq] at h
        rw [← h]
        rcases hCases with hIs | hIn
        · rw [hIs]
          exact rankLe_refl _
        · exact rankLe_trans ((rankLeBool_iff _ _).mp hLe) (ih hRest other hIn)
      · simp only [firstInOrder, hRest, hLe, Bool.false_eq_true, ↓reduceIte,
          Option.some.injEq] at h
        rw [← h]
        rcases hCases with hIs | hIn
        · rw [hIs]
          rcases rankLe_total (accountRankKey a nowSecs) (accountRankKey b nowSecs) with hAb | hBa
          · exact absurd ((rankLeBool_iff _ _).mpr hAb) hLe
          · exact hBa
        · exact ih hRest other hIn

private theorem firstForSession_none {s : PoolState} {req : AcquireRequest} {now : Nat}
    {ls : List AccountEntry} (h : firstForSession s req now ls = none) : ls = [] := by
  unfold firstForSession at h
  cases hp : firstInOrder now (ls.filter (preferred s req now)) with
  | none =>
    simp only [hp] at h
    exact firstInOrder_none h
  | some _ => simp [hp] at h

private theorem firstForSession_spec {s : PoolState} {req : AcquireRequest} {now : Nat}
    {ls : List AccountEntry} {acc : AccountEntry} (h : firstForSession s req now ls = some acc) :
    acc ∈ ls ∧ ∀ other ∈ ls, leaseLe s req now acc other := by
  unfold firstForSession at h
  cases hp : firstInOrder now (ls.filter (preferred s req now)) with
  | some winner =>
    simp only [hp, Option.some.injEq] at h
    rw [h] at hp
    have hm := List.mem_filter.mp (firstInOrder_mem hp)
    refine ⟨hm.1, ?_⟩
    intro other hIn
    refine ⟨fun _ => hm.2, ?_⟩
    intro hEqual
    exact firstInOrder_least hp other (List.mem_filter.mpr ⟨hIn, hEqual.symm.trans hm.2⟩)
  | none =>
    simp only [hp] at h
    refine ⟨firstInOrder_mem h, ?_⟩
    intro other hIn
    refine ⟨?_, fun _ => firstInOrder_least h other hIn⟩
    intro hPref
    have hBad : other ∈ ls.filter (preferred s req now) := List.mem_filter.mpr ⟨hIn, hPref⟩
    rw [firstInOrder_none hp] at hBad
    cases hBad

private theorem mem_candidates {s : PoolState} {req : AcquireRequest} {reserve own : Bool}
    {nowSecs : Nat} {acc : AccountEntry} :
    acc ∈ candidates s req reserve nowSecs own ↔
      acc ∈ s.accounts ∧ (acc.provider == req.provider) = own ∧
        mayServe s req reserve nowSecs acc = true := by
  simp only [candidates, List.mem_filter, Bool.and_eq_true, beq_iff_eq]

private theorem no_own_candidate {s : PoolState} {req : AcquireRequest} {reserve : Bool}
    {nowSecs : Nat} (h : firstForSession s req nowSecs (candidates s req reserve nowSecs true) = none) :
    ∀ own ∈ s.accounts, own.provider = req.provider →
      mayServe s req reserve nowSecs own = false := by
  intro own hMem hProvider
  cases hServes : mayServe s req reserve nowSecs own with
  | false => rfl
  | true =>
    have hIn : own ∈ candidates s req reserve nowSecs true :=
      mem_candidates.mpr ⟨hMem, beq_iff_eq.mpr hProvider, hServes⟩
    rw [firstForSession_none h] at hIn
    cases hIn

private theorem selectCandidate_spec {s : PoolState} {req : AcquireRequest}
    {policy : RoutingPolicy} {reserve : Bool} {nowSecs : Nat} {acc : AccountEntry}
    (h : selectCandidate s req policy reserve nowSecs = some acc) :
    acc ∈ s.accounts ∧ mayServe s req reserve nowSecs acc = true ∧
    (acc.provider = req.provider ∨
      (policy.allowCrossProvider = true ∧ req.allowCrossProvider = true ∧
        ∀ own ∈ s.accounts, own.provider = req.provider →
          mayServe s req reserve nowSecs own = false)) ∧
    ∀ other ∈ s.accounts, mayServe s req reserve nowSecs other = true →
      (other.provider = req.provider ↔ acc.provider = req.provider) →
      leaseLe s req nowSecs acc other := by
  unfold selectCandidate at h
  cases hOwn : firstForSession s req nowSecs (candidates s req reserve nowSecs true) with
  | some first =>
    simp only [hOwn, Option.some.injEq] at h
    rw [h] at hOwn
    have hAcc := mem_candidates.mp (firstForSession_spec hOwn).1
    have hSame : acc.provider = req.provider := beq_iff_eq.mp hAcc.2.1
    refine ⟨hAcc.1, hAcc.2.2, Or.inl hSame, ?_⟩
    intro other hMem hServes hKind
    exact (firstForSession_spec hOwn).2 other
      (mem_candidates.mpr ⟨hMem, beq_iff_eq.mpr (hKind.mpr hSame), hServes⟩)
  | none =>
    simp only [hOwn] at h
    by_cases hCross : (policy.allowCrossProvider && req.allowCrossProvider) = true
    · simp only [hCross, ↓reduceIte] at h
      have hAcc := mem_candidates.mp (firstForSession_spec h).1
      have hOther : acc.provider ≠ req.provider := by simpa using hAcc.2.1
      rw [Bool.and_eq_true] at hCross
      refine ⟨hAcc.1, hAcc.2.2, Or.inr ⟨hCross.1, hCross.2, no_own_candidate hOwn⟩, ?_⟩
      intro other hMem hServes hKind
      have hNe : other.provider ≠ req.provider := fun hSame => hOther (hKind.mp hSame)
      exact (firstForSession_spec h).2 other
        (mem_candidates.mpr ⟨hMem, by simpa using hNe, hServes⟩)
    · simp only [hCross, Bool.false_eq_true, ↓reduceIte] at h
      cases h

private theorem acquirePool_none {s : PoolState} {req : AcquireRequest} {policy : RoutingPolicy}
    {reserve : Bool} {nowSecs : Nat} (h : selectCandidate s req policy reserve nowSecs = none) :
    acquirePool s req nowSecs policy reserve = (s, none) := by
  simp only [acquirePool, h]

private theorem acquirePool_some {s : PoolState} {req : AcquireRequest} {policy : RoutingPolicy}
    {reserve : Bool} {nowSecs : Nat} {acc : AccountEntry}
    (h : selectCandidate s req policy reserve nowSecs = some acc) :
    acquirePool s req nowSecs policy reserve =
      ((acquire s req.sessionId req.hostId acc.id req.tier nowSecs req.ttlSecs acc.provider).1,
        some (acquire s req.sessionId req.hostId acc.id req.tier nowSecs req.ttlSecs
          acc.provider).2) := by
  simp only [acquirePool, h]

/-- Whatever a session asks for, `acquirePool` adds at most the one lease it returns, leaves
the accounts and every other lease alone, and keeps the fencing tokens unique and below the
next one. -/
theorem acquirePool_preserves_invariants
    (s : PoolState) (req : AcquireRequest) (nowSecs : Nat) (policy : RoutingPolicy)
    (reserve : Bool) (hBelow : allTokensBelowNext s) (hUniq : tokensUnique s) :
    allTokensBelowNext (acquirePool s req nowSecs policy reserve).1 ∧
    tokensUnique (acquirePool s req nowSecs policy reserve).1 ∧
    (acquirePool s req nowSecs policy reserve).1.accounts = s.accounts ∧
    (acquirePool s req nowSecs policy reserve).1.leases =
      (acquirePool s req nowSecs policy reserve).2.toList ++ s.leases := by
  cases hSel : selectCandidate s req policy reserve nowSecs with
  | none =>
    rw [acquirePool_none hSel]
    exact ⟨hBelow, hUniq, rfl, rfl⟩
  | some acc =>
    rw [acquirePool_some hSel]
    exact ⟨(acquire_preserves_fencing_monotonic s req.sessionId req.hostId acc.id
        req.tier nowSecs req.ttlSecs acc.provider hBelow).2.2,
      acquire_preserves_tokensUnique s req.sessionId req.hostId acc.id
        req.tier nowSecs req.ttlSecs acc.provider hBelow hUniq, rfl, rfl⟩

/-- A session gets the tier it asked for, on a login that can take it, before every other
login of the same kind that could. The login belongs to another provider only when the
request and the policy allow that and no login of the session's own provider can take it. -/
theorem acquirePool_spec
    (s : PoolState) (req : AcquireRequest) (nowSecs : Nat) (policy : RoutingPolicy)
    (reserve : Bool) (l : Lease)
    (h : (acquirePool s req nowSecs policy reserve).2 = some l) :
    l.tier = req.tier ∧
    ∃ acc ∈ s.accounts, acc.id = l.accountId ∧ acc.provider = l.provider ∧
      mayServe s req reserve nowSecs acc = true ∧
      (acc.provider = req.provider ∨
        (policy.allowCrossProvider = true ∧ req.allowCrossProvider = true ∧
          ∀ own ∈ s.accounts, own.provider = req.provider →
            mayServe s req reserve nowSecs own = false)) ∧
      ∀ other ∈ s.accounts, mayServe s req reserve nowSecs other = true →
        (other.provider = req.provider ↔ acc.provider = req.provider) →
        leaseLe s req nowSecs acc other := by
  cases hSel : selectCandidate s req policy reserve nowSecs with
  | none =>
    rw [acquirePool_none hSel] at h
    simp at h
  | some acc =>
    rw [acquirePool_some hSel] at h
    rcases selectCandidate_spec hSel with ⟨hMem, hServes, hProvider, hFirst⟩
    rw [← Option.some.inj h]
    exact ⟨rfl, acc, hMem, rfl, rfl, hServes, hProvider, hFirst⟩

/-- A session waits only when no login of its own provider can take it, and those of other
providers can't either or aren't allowed. Asking changes nothing then. -/
theorem acquirePool_waits
    (s : PoolState) (req : AcquireRequest) (nowSecs : Nat) (policy : RoutingPolicy)
    (reserve : Bool) (h : (acquirePool s req nowSecs policy reserve).2 = none) :
    (acquirePool s req nowSecs policy reserve).1 = s ∧
    ∀ acc ∈ s.accounts, mayServe s req reserve nowSecs acc = true →
      acc.provider ≠ req.provider ∧
      (policy.allowCrossProvider && req.allowCrossProvider) = false := by
  cases hSel : selectCandidate s req policy reserve nowSecs with
  | some acc =>
    rw [acquirePool_some hSel] at h
    simp at h
  | none =>
    rw [acquirePool_none hSel]
    refine ⟨rfl, ?_⟩
    intro acc hMem hServes
    unfold selectCandidate at hSel
    cases hOwn : firstForSession s req nowSecs (candidates s req reserve nowSecs true) with
    | some first =>
      simp only [hOwn] at hSel
      cases hSel
    | none =>
      have hNe : acc.provider ≠ req.provider := by
        intro hSame
        rw [no_own_candidate hOwn acc hMem hSame] at hServes
        cases hServes
      refine ⟨hNe, ?_⟩
      cases hCross : policy.allowCrossProvider && req.allowCrossProvider with
      | false => rfl
      | true =>
        simp only [hOwn, hCross, ↓reduceIte] at hSel
        have hIn : acc ∈ candidates s req reserve nowSecs false :=
          mem_candidates.mpr ⟨hMem, by simpa using hNe, hServes⟩
        rw [firstForSession_none hSel] at hIn
        cases hIn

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

private theorem renew_filter_len (ls : List Lease) (token newExp : Nat) (p : Lease → Bool)
    (hp : ∀ l : Lease, p { l with expiresAtSecs := newExp } = p l) :
    ((ls.map fun cur =>
        if cur.token == token then { cur with expiresAtSecs := newExp } else cur).filter p).length =
    (ls.filter p).length := by
  induction ls with
  | nil => rfl
  | cons hd tl ih =>
    have hSame := hp hd
    simp only [List.map_cons]
    by_cases hTok : (hd.token == token) = true
    · simp only [hTok, ↓reduceIte, List.filter_cons, hSame]
      by_cases hPred : p hd = true <;>
        simp only [hPred, ↓reduceIte, Bool.false_eq_true, List.length_cons, ih]
    · simp only [hTok, Bool.false_eq_true, ↓reduceIte, List.filter_cons]
      by_cases hPred : p hd = true <;>
        simp only [hPred, ↓reduceIte, Bool.false_eq_true, List.length_cons, ih]

/-- `renew` leaves both counts of every account unchanged. -/
theorem renew_preserves_counts
    (s : PoolState) (accountId : String) (token nowSecs ttlSecs : Nat) :
    activeSessions (renew s token nowSecs ttlSecs).1 accountId = activeSessions s accountId ∧
    activeFrontier (renew s token nowSecs ttlSecs).1 accountId = activeFrontier s accountId := by
  unfold renew
  cases hFind : s.leases.find? (fun l => l.token == token) with
  | none => exact ⟨rfl, rfl⟩
  | some l =>
    dsimp only
    by_cases hLive : decide (nowSecs < l.expiresAtSecs) = true
    · rw [ite_eq_left hLive]
      exact ⟨renew_filter_len s.leases token (leaseDeadline nowSecs ttlSecs)
          (fun l => l.accountId == accountId) (fun _ => rfl),
        renew_filter_len s.leases token (leaseDeadline nowSecs ttlSecs)
          (fun l => l.accountId == accountId && l.tier == ModelTier.Frontier) (fun _ => rfl)⟩
    · rw [ite_eq_right hLive]
      exact ⟨rfl, rfl⟩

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

/-- `release` never raises an account's counts. -/
theorem release_never_adds (s : PoolState) (accountId : String) (token : Nat) :
    activeSessions (release s token) accountId ≤ activeSessions s accountId ∧
    activeFrontier (release s token) accountId ≤ activeFrontier s accountId := by
  simp only [activeSessions, activeFrontier, release]
  exact ⟨filter_filter_le s.leases _ _, filter_filter_le s.leases _ _⟩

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

/-- `expire` never raises an account's counts. -/
theorem expire_never_adds (s : PoolState) (accountId : String) (nowSecs : Nat) :
    activeSessions (expire s nowSecs) accountId ≤ activeSessions s accountId ∧
    activeFrontier (expire s nowSecs) accountId ≤ activeFrontier s accountId := by
  simp only [activeSessions, activeFrontier, expire]
  exact ⟨filter_filter_le s.leases _ _, filter_filter_le s.leases _ _⟩

end VaporProofs
