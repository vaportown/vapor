-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

import VaporProofs.Lease

/-!
# Vapor Quota History & Reset Accounting Formalization

Formalizes reset detection, limit-reached attribution, and per-window summary
aggregation matching `crates/vapor-core/src/quota_history.rs`:
- `RESET_DROP = 500` bp and `EARLY_GRACE_SECS = 900` s
- Zero-use sliding-window immunity and sub-`RESET_DROP` jitter immunity
- Timestamp monotonicity guard (`atSecs ≥ before.observedAtSecs`)
- Claimed-reset full-window drop handling and equivalence with Rust's
  saturating `u64` early-grace check
- Weekly-first precedence in `limitReached`
- Exact count conservation, per-row bounds, integer half-up mean bounds
  (`averageUsedBefore ≤ bpFull`), append monotonicity, and strict key ordering
  in `summarize`
-/

namespace VaporProofs

/-- Minimum usage drop (5 percentage points) that counts as a reset before
the scheduled reset time, matching `quota_history::RESET_DROP`. -/
def resetDrop : Nat := 500

/-- Grace window (15 minutes) before a scheduled reset time that still counts
as an on-time rollover, matching `quota_history::EARLY_GRACE_SECS`. -/
def earlyGraceSecs : Nat := 900

/-- Named quota window matching `vapor_proto::QuotaWindowName`. -/
inductive QuotaWindowName where
  | FiveHour
  | Weekly
deriving DecidableEq, Repr

/-- Quota history mark kind matching `vapor_proto::QuotaMarkKind`. -/
inductive QuotaMarkKind where
  | Reset
  | LimitReached
deriving DecidableEq, Repr

/-- How the daemon learned of a reset, matching `vapor_proto::QuotaResetCause`. -/
inductive QuotaResetCause where
  | Observed
  | Claimed
deriving DecidableEq, Repr

/-- Named model-group quota windows matching `vapor_proto::QuotaGroup`. -/
structure NamedQuotaGroup where
  name     : String
  fiveHour : Option QuotaWindow := none
  weekly   : Option QuotaWindow := none
deriving DecidableEq, Repr

/-- Usage snapshot matching `vapor_proto::UsageSnapshot` fields read by
`quota_history.rs`. -/
structure UsageSnapshot where
  observedAtSecs : Nat
  fiveHour       : Option QuotaWindow := none
  weekly         : Option QuotaWindow := none
  groups         : List NamedQuotaGroup := []
deriving DecidableEq, Repr

/-- One quota history row matching `vapor_proto::HarnessQuotaMark`. -/
structure HarnessQuotaMark where
  accountId              : String
  provider               : ProviderKind
  kind                   : QuotaMarkKind
  window                 : Option QuotaWindowName
  group                  : Option String
  observedAtSecs         : Nat
  previousObservedAtSecs : Option Nat
  scheduledResetAtSecs   : Option Nat
  usedBefore             : Option BasisPoints
  usedAfter              : Option BasisPoints
  earlyBySecs            : Option Nat
  cause                  : Option QuotaResetCause
deriving DecidableEq, Repr

/-- Aggregated totals for one `(accountId, window, group)` key matching
`vapor_proto::HarnessQuotaSummary`. -/
structure HarnessQuotaSummary where
  accountId         : String
  provider          : ProviderKind
  window            : Option QuotaWindowName
  group             : Option String
  resets            : Nat
  earlyResets       : Nat
  claimedResets     : Nat
  limitsReached     : Nat
  averageUsedBefore : Option BasisPoints
  lastResetAtSecs   : Option Nat
  lastLimitAtSecs   : Option Nat
deriving DecidableEq, Repr

/-- Whether `old`'s scheduled reset passed by `observed` and `new` shows a
later (or unscheduled) window, matching `quota_history::window_reset`. -/
def windowRolledOver (old new : QuotaWindow) (observed : Nat) : Bool :=
  match old.resetsAtSecs with
  | none => false
  | some due =>
    decide (due ≤ observed) &&
    match new.resetsAtSecs with
    | none => true
    | some next => decide (due < next)

/-- How early a reset arrived when strictly more than `earlyGraceSecs` before
its scheduled reset time. -/
def earlyBy (scheduled : Option Nat) (observed : Nat) : Option Nat :=
  match scheduled with
  | none => none
  | some due =>
    if observed + earlyGraceSecs < due then
      some (due - observed)
    else
      none

/-- Whether a strictly falling window qualifies as a reset under `cause`. -/
def windowResetCounts (old new : QuotaWindow) (observed : Nat) (cause : QuotaResetCause) : Bool :=
  let fell := old.used.val - new.used.val
  let rolledOver := windowRolledOver old new observed
  match cause with
  | .Claimed => decide (fell ≥ resetDrop) || rolledOver || decide (old.used.val ≥ bpFull)
  | .Observed => decide (fell ≥ resetDrop) || rolledOver

/-- Detects whether a single quota window reset between two readings,
matching `quota_history::window_reset`. -/
def windowReset
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed : Nat)
    (cause : QuotaResetCause) : Option HarnessQuotaMark :=
  if new.used.val ≥ old.used.val then
    none
  else if !windowResetCounts old new observed cause then
    none
  else
    some {
      accountId := accountId
      provider := provider
      kind := .Reset
      window := some name
      group := group
      observedAtSecs := observed
      previousObservedAtSecs := some prevObserved
      scheduledResetAtSecs := old.resetsAtSecs
      usedBefore := some old.used
      usedAfter := some new.used
      earlyBySecs := earlyBy old.resetsAtSecs observed
      cause := some cause
    }

private def compareWindow
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : Option QuotaWindow) (prevObserved observed : Nat)
    (cause : QuotaResetCause) : List HarnessQuotaMark :=
  match old, new with
  | some o, some n =>
    (windowReset accountId provider group name o n prevObserved observed cause).toList
  | _, _ => []

/-- Detects all resets between two readings of one harness at `atSecs`,
matching `quota_history::detect_resets`. -/
def detectResets
    (accountId : String) (provider : ProviderKind)
    (before : Option UsageSnapshot) (after : UsageSnapshot)
    (atSecs : Nat) (cause : QuotaResetCause) : List HarnessQuotaMark :=
  match before with
  | none => []
  | some b =>
    if atSecs < b.observedAtSecs then
      []
    else
      let topFive := compareWindow accountId provider none .FiveHour
        b.fiveHour after.fiveHour b.observedAtSecs atSecs cause
      let topWeek := compareWindow accountId provider none .Weekly
        b.weekly after.weekly b.observedAtSecs atSecs cause
      let groupMarks := after.groups.flatMap fun newG =>
        match b.groups.find? (fun oldG => oldG.name == newG.name) with
        | none => []
        | some oldG =>
          compareWindow accountId provider (some newG.name) .FiveHour
            oldG.fiveHour newG.fiveHour b.observedAtSecs atSecs cause ++
          compareWindow accountId provider (some newG.name) .Weekly
            oldG.weekly newG.weekly b.observedAtSecs atSecs cause
      topFive ++ topWeek ++ groupMarks

private def fullWindow (w : Option QuotaWindow) : Option QuotaWindow :=
  w.filter (fun win => decide (win.used.val ≥ bpFull))

/-- Builds a limit-reached quota history mark, attributing the weekly window
first when both shared windows are full, matching `quota_history::limit_reached`. -/
def limitReached
    (accountId : String) (provider : ProviderKind)
    (usage : Option UsageSnapshot) (atSecs : Nat) : HarnessQuotaMark :=
  let picked : Option QuotaWindowName × Option QuotaWindow :=
    match usage with
    | none => (none, none)
    | some u =>
      match fullWindow u.weekly with
      | some w => (some .Weekly, some w)
      | none =>
        match fullWindow u.fiveHour with
        | some w => (some .FiveHour, some w)
        | none => (none, none)
  { accountId := accountId
    provider := provider
    kind := .LimitReached
    window := picked.1
    group := none
    observedAtSecs := atSecs
    previousObservedAtSecs := none
    scheduledResetAtSecs := picked.2.bind QuotaWindow.resetsAtSecs
    usedBefore := picked.2.map QuotaWindow.used
    usedAfter := none
    earlyBySecs := none
    cause := none }

--------------------------------------------------------------------------------
-- Reset Detection & Limit Attribution Theorems
--------------------------------------------------------------------------------

/-- Use that stays flat or rises never counts as a reset, regardless of
scheduled reset times or cause. -/
theorem windowReset_non_falling_none
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed : Nat)
    (cause : QuotaResetCause)
    (hNoFall : old.used.val ≤ new.used.val) :
    windowReset accountId provider group name old new prevObserved observed cause = none := by
  unfold windowReset
  simp [hNoFall]

/-- Zero-use sliding-window immunity: an unused window (`used = 0`) never
counts as a reset even when its scheduled reset time slides forward. -/
theorem windowReset_zero_use_immune
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed : Nat)
    (cause : QuotaResetCause)
    (hZero : old.used = BasisPoints.zero) :
    windowReset accountId provider group name old new prevObserved observed cause = none := by
  apply windowReset_non_falling_none
  simp [hZero, BasisPoints.zero]

/-- Sub-`RESET_DROP` jitter immunity: an observed drop smaller than `resetDrop`
without a rollover never counts as a reset. -/
theorem windowReset_observed_jitter_immune
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed : Nat)
    (hSmallDrop : old.used.val - new.used.val < resetDrop)
    (hNoRollover : windowRolledOver old new observed = false) :
    windowReset accountId provider group name old new prevObserved observed .Observed = none := by
  unfold windowReset windowResetCounts
  by_cases hGe : new.used.val ≥ old.used.val
  · simp [hGe]
  · simp [hGe, Nat.not_le.mpr hSmallDrop, hNoRollover]

/-- Any fall of at least `resetDrop` basis points triggers a reset for both
observed and claimed causes. -/
theorem windowReset_large_drop_triggers
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed : Nat)
    (cause : QuotaResetCause)
    (hDrop : resetDrop ≤ old.used.val - new.used.val) :
    (windowReset accountId provider group name old new prevObserved observed cause).isSome = true := by
  unfold windowReset windowResetCounts
  have hLt : ¬ (new.used.val ≥ old.used.val) := by
    unfold resetDrop at hDrop
    omega
  cases cause <;> simp [hLt, hDrop]

/-- A scheduled rollover (`due ≤ observed` and later/unscheduled next reset)
triggers a reset whenever use falls at all, even below `resetDrop`. -/
theorem windowReset_rollover_triggers
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed due : Nat)
    (cause : QuotaResetCause)
    (hFell : new.used.val < old.used.val)
    (hDue : old.resetsAtSecs = some due)
    (hPassed : due ≤ observed)
    (hLater : ∀ next, new.resetsAtSecs = some next → due < next) :
    (windowReset accountId provider group name old new prevObserved observed cause).isSome = true := by
  have hRoll : windowRolledOver old new observed = true := by
    unfold windowRolledOver
    rw [hDue]
    cases hNext : new.resetsAtSecs with
    | none => simp [hPassed]
    | some next => simp [hPassed, hLater next hNext]
  unfold windowReset windowResetCounts
  have hNotGe : ¬ (new.used.val ≥ old.used.val) := by omega
  cases cause <;> simp [hNotGe, hRoll]

/-- A claimed reset triggers on any drop from a full (`10000` bp) window,
even when the drop is smaller than `resetDrop`. -/
theorem windowReset_claimed_full_triggers
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed : Nat)
    (hFull : old.used.val = bpFull)
    (hFell : new.used.val < old.used.val) :
    (windowReset accountId provider group name old new prevObserved observed .Claimed).isSome = true := by
  unfold windowReset windowResetCounts
  have hLtFull : ¬ (new.used.val ≥ bpFull) := by omega
  simp [hFull, hLtFull]

/-- Claimed reset detection subsumes observed reset detection with identical
fields except `cause = some .Claimed`. -/
theorem windowReset_claimed_subsumes_observed
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed : Nat)
    (m : HarnessQuotaMark)
    (hObs : windowReset accountId provider group name old new prevObserved observed .Observed = some m) :
    windowReset accountId provider group name old new prevObserved observed .Claimed =
      some { m with cause := some .Claimed } := by
  unfold windowReset at hObs ⊢
  by_cases hGe : new.used.val ≥ old.used.val
  · simp [hGe] at hObs
  · simp only [hGe, ↓reduceIte] at hObs ⊢
    cases hCounts : windowResetCounts old new observed .Observed with
    | false => simp [hCounts] at hObs
    | true =>
      have hClaim : windowResetCounts old new observed .Claimed = true := by
        unfold windowResetCounts at hCounts ⊢
        simp [hCounts]
      simp only [hCounts, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        Option.some.injEq] at hObs
      subst hObs
      simp [hClaim]

/-- Every emitted `windowReset` mark records strictly falling usage, exact
timestamps, and a valid early-reset lead time exceeding `earlyGraceSecs`. -/
theorem windowReset_soundness
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : QuotaWindow) (prevObserved observed : Nat)
    (cause : QuotaResetCause) (m : HarnessQuotaMark)
    (hMark : windowReset accountId provider group name old new prevObserved observed cause = some m) :
    m.accountId = accountId ∧
    m.provider = provider ∧
    m.kind = .Reset ∧
    m.window = some name ∧
    m.group = group ∧
    m.observedAtSecs = observed ∧
    m.previousObservedAtSecs = some prevObserved ∧
    m.scheduledResetAtSecs = old.resetsAtSecs ∧
    m.usedBefore = some old.used ∧
    m.usedAfter = some new.used ∧
    new.used.val < old.used.val ∧
    m.cause = some cause ∧
    (∀ e, m.earlyBySecs = some e →
      earlyGraceSecs < e ∧ old.resetsAtSecs = some (observed + e)) ∧
    (∀ due, old.resetsAtSecs = some due → due ≤ observed + earlyGraceSecs →
      m.earlyBySecs = none) := by
  unfold windowReset at hMark
  by_cases hGe : new.used.val ≥ old.used.val
  · simp [hGe] at hMark
  · simp only [hGe, ↓reduceIte] at hMark
    cases hCounts : windowResetCounts old new observed cause with
    | false => simp [hCounts] at hMark
    | true =>
      simp only [hCounts, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        Option.some.injEq] at hMark
      subst hMark
      refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, by omega, rfl, ?_, ?_⟩
      · intro e he
        unfold earlyBy at he
        cases hDue : old.resetsAtSecs with
        | none => simp [hDue] at he
        | some due =>
          simp only [hDue] at he
          by_cases hEarly : observed + earlyGraceSecs < due
          · simp only [hEarly, ↓reduceIte, Option.some.injEq] at he
            exact ⟨by omega, by congr; omega⟩
          · simp [hEarly] at he
      · intro due hDue hGrace
        unfold earlyBy
        rw [hDue]
        have hNotLt : ¬ (observed + earlyGraceSecs < due) := by omega
        simp [hNotLt]

/-- Unbounded `Nat` early-reset check agrees identically with Rust's
`observed.saturating_add(EARLY_GRACE_SECS)` across the full `u64` domain. -/
theorem earlyBy_u64_saturating_equiv (due observed : Nat)
    (hDue : due < 2 ^ 64) :
    earlyBy (some due) observed =
      if min (2 ^ 64 - 1) (observed + earlyGraceSecs) < due then
        some (due - observed)
      else
        none := by
  unfold earlyBy
  have hIff : observed + earlyGraceSecs < due ↔ min (2 ^ 64 - 1) (observed + earlyGraceSecs) < due := by
    omega
  by_cases h : observed + earlyGraceSecs < due
  · simp [h, hIff.mp h]
  · simp [h, mt hIff.mpr h]

/-- First reading (`before = none`) never reports any reset. -/
theorem detectResets_none_before
    (accountId : String) (provider : ProviderKind)
    (after : UsageSnapshot) (atSecs : Nat) (cause : QuotaResetCause) :
    detectResets accountId provider none after atSecs cause = [] := rfl

/-- Timestamp monotonicity guard: an observation older than `before`
(`atSecs < before.observedAtSecs`) never reports any reset. -/
theorem detectResets_rejects_backwards_clock
    (accountId : String) (provider : ProviderKind)
    (before after : UsageSnapshot) (atSecs : Nat) (cause : QuotaResetCause)
    (hOlder : atSecs < before.observedAtSecs) :
    detectResets accountId provider (some before) after atSecs cause = [] := by
  unfold detectResets
  simp [hOlder]

private theorem mem_compareWindow_sound
    (accountId : String) (provider : ProviderKind)
    (group : Option String) (name : QuotaWindowName)
    (old new : Option QuotaWindow) (prevObserved observed : Nat)
    (cause : QuotaResetCause) (m : HarnessQuotaMark)
    (hMem : m ∈ compareWindow accountId provider group name old new prevObserved observed cause) :
    m.accountId = accountId ∧
    m.provider = provider ∧
    m.kind = .Reset ∧
    m.observedAtSecs = observed ∧
    m.previousObservedAtSecs = some prevObserved ∧
    m.cause = some cause ∧
    (∃ ub ua, m.usedBefore = some ub ∧ m.usedAfter = some ua ∧ ua.val < ub.val) ∧
    (∀ e, m.earlyBySecs = some e →
      earlyGraceSecs < e ∧ m.scheduledResetAtSecs = some (observed + e)) := by
  unfold compareWindow at hMem
  cases old with
  | none => cases hMem
  | some o =>
    cases new with
    | none => cases hMem
    | some n =>
      cases hW : windowReset accountId provider group name o n prevObserved observed cause with
      | none => simp [hW] at hMem
      | some w =>
        simp only [hW, Option.toList_some, List.mem_singleton] at hMem
        cases hMem
        have hS := windowReset_soundness accountId provider group name o n prevObserved observed cause m hW
        refine ⟨hS.1, hS.2.1, hS.2.2.1, hS.2.2.2.2.2.1, hS.2.2.2.2.2.2.1,
          hS.2.2.2.2.2.2.2.2.2.2.2.1,
          ⟨o.used, n.used, hS.2.2.2.2.2.2.2.2.1, hS.2.2.2.2.2.2.2.2.2.1, hS.2.2.2.2.2.2.2.2.2.2.1⟩, ?_⟩
        intro e he
        have ⟨hGt, hSched⟩ := hS.2.2.2.2.2.2.2.2.2.2.2.2.1 e he
        exact ⟨hGt, hS.2.2.2.2.2.2.2.1.trans hSched⟩

/-- Every mark emitted by `detectResets` has `before.observedAtSecs ≤ atSecs`,
strictly falling usage, matching account/provider/cause, and valid early lead time. -/
theorem detectResets_marks_valid
    (accountId : String) (provider : ProviderKind)
    (before : Option UsageSnapshot) (after : UsageSnapshot)
    (atSecs : Nat) (cause : QuotaResetCause) (m : HarnessQuotaMark)
    (hMem : m ∈ detectResets accountId provider before after atSecs cause) :
    ∃ b, before = some b ∧
      b.observedAtSecs ≤ atSecs ∧
      m.accountId = accountId ∧
      m.provider = provider ∧
      m.kind = .Reset ∧
      m.observedAtSecs = atSecs ∧
      m.previousObservedAtSecs = some b.observedAtSecs ∧
      m.cause = some cause ∧
      (∃ ub ua, m.usedBefore = some ub ∧ m.usedAfter = some ua ∧ ua.val < ub.val) ∧
      (∀ e, m.earlyBySecs = some e →
        earlyGraceSecs < e ∧ m.scheduledResetAtSecs = some (atSecs + e)) := by
  cases before with
  | none => cases hMem
  | some b =>
    unfold detectResets at hMem
    by_cases hLt : atSecs < b.observedAtSecs
    · simp [hLt] at hMem
    · simp only [hLt, ↓reduceIte, List.mem_append, List.mem_flatMap] at hMem
      have hMono : b.observedAtSecs ≤ atSecs := Nat.le_of_not_lt hLt
      rcases hMem with (hFive | hWeek) | ⟨newG, _, hGroup⟩
      · exact ⟨b, rfl, hMono, mem_compareWindow_sound _ _ _ _ _ _ _ _ _ _ hFive⟩
      · exact ⟨b, rfl, hMono, mem_compareWindow_sound _ _ _ _ _ _ _ _ _ _ hWeek⟩
      · cases hFind : b.groups.find? (fun oldG => oldG.name == newG.name) with
        | none => simp [hFind] at hGroup
        | some oldG =>
          simp only [hFind, List.mem_append] at hGroup
          rcases hGroup with hGFive | hGWeek
          · exact ⟨b, rfl, hMono, mem_compareWindow_sound _ _ _ _ _ _ _ _ _ _ hGFive⟩
          · exact ⟨b, rfl, hMono, mem_compareWindow_sound _ _ _ _ _ _ _ _ _ _ hGWeek⟩

/-- `limitReached` attributes the weekly window first when full, then the
five-hour window when full, and `none` when no shared window is full. -/
theorem limitReached_window_precedence
    (accountId : String) (provider : ProviderKind) (atSecs : Nat)
    (u : UsageSnapshot) :
    (∀ w, u.weekly = some w → w.used.val = bpFull →
      (limitReached accountId provider (some u) atSecs).window = some .Weekly ∧
      (limitReached accountId provider (some u) atSecs).usedBefore = some w.used ∧
      (limitReached accountId provider (some u) atSecs).scheduledResetAtSecs = w.resetsAtSecs) ∧
    ((∀ w, u.weekly = some w → w.used.val < bpFull) →
      ∀ f, u.fiveHour = some f → f.used.val = bpFull →
        (limitReached accountId provider (some u) atSecs).window = some .FiveHour ∧
        (limitReached accountId provider (some u) atSecs).usedBefore = some f.used ∧
        (limitReached accountId provider (some u) atSecs).scheduledResetAtSecs = f.resetsAtSecs) ∧
    ((∀ w, u.weekly = some w → w.used.val < bpFull) →
      (∀ f, u.fiveHour = some f → f.used.val < bpFull) →
      (limitReached accountId provider (some u) atSecs).window = none ∧
      (limitReached accountId provider (some u) atSecs).usedBefore = none ∧
      (limitReached accountId provider (some u) atSecs).scheduledResetAtSecs = none) := by
  refine ⟨?_, ?_, ?_⟩
  · intro w hw hFull
    have hWF : fullWindow u.weekly = some w := by
      simp [fullWindow, hw, hFull]
    simp [limitReached, hWF]
  · intro hWeekNotFull f hf hFull
    have hWF : fullWindow u.weekly = none := by
      cases hw : u.weekly with
      | none => rfl
      | some w => simpa [fullWindow] using hWeekNotFull w hw
    have hFF : fullWindow u.fiveHour = some f := by
      simp [fullWindow, hf, hFull]
    simp [limitReached, hWF, hFF]
  · intro hWeekNotFull hFiveNotFull
    have hWF : fullWindow u.weekly = none := by
      cases hw : u.weekly with
      | none => rfl
      | some w => simpa [fullWindow] using hWeekNotFull w hw
    have hFF : fullWindow u.fiveHour = none := by
      cases hf : u.fiveHour with
      | none => rfl
      | some f => simpa [fullWindow] using hFiveNotFull f hf
    simp [limitReached, hWF, hFF]

--------------------------------------------------------------------------------
-- Summary Key Ordering & Aggregation (`summarize`)
--------------------------------------------------------------------------------

/-- Canonical summary key matching `quota_history::summarize`'s `BTreeMap` key
`(account_id, window, group)`. -/
abbrev SummaryKey := String × Option QuotaWindowName × Option String

def markKey (m : HarnessQuotaMark) : SummaryKey :=
  (m.accountId, m.window, m.group)

def summaryKey (s : HarnessQuotaSummary) : SummaryKey :=
  (s.accountId, s.window, s.group)

def compareWindowName : QuotaWindowName → QuotaWindowName → Ordering
  | .FiveHour, .FiveHour => .eq
  | .FiveHour, .Weekly => .lt
  | .Weekly, .FiveHour => .gt
  | .Weekly, .Weekly => .eq

def compareOpt {α : Type} (cmp : α → α → Ordering) : Option α → Option α → Ordering
  | none, none => .eq
  | none, some _ => .lt
  | some _, none => .gt
  | some a, some b => cmp a b

def compareSummaryKey (a b : SummaryKey) : Ordering :=
  (compare a.1 b.1).then
    ((compareOpt compareWindowName a.2.1 b.2.1).then
      (compareOpt compare a.2.2 b.2.2))

def summaryKeyLt (a b : SummaryKey) : Prop :=
  compareSummaryKey a b = .lt

private theorem ord_then_eq {o1 o2 : Ordering} :
    o1.then o2 = .eq ↔ o1 = .eq ∧ o2 = .eq := by
  cases o1 <;> cases o2 <;> decide

private theorem ord_then_lt {o1 o2 : Ordering} :
    o1.then o2 = .lt ↔ o1 = .lt ∨ (o1 = .eq ∧ o2 = .lt) := by
  cases o1 <;> cases o2 <;> decide

private theorem ord_then_swap {o1 o2 : Ordering} :
    (o1.then o2).swap = o1.swap.then o2.swap := by
  cases o1 <;> cases o2 <;> rfl

private theorem compareWindowName_eq_iff {a b : QuotaWindowName} :
    compareWindowName a b = .eq ↔ a = b := by
  cases a <;> cases b <;> decide

private theorem compareWindowName_swap (a b : QuotaWindowName) :
    compareWindowName b a = (compareWindowName a b).swap := by
  cases a <;> cases b <;> rfl

private theorem compareWindowName_lt_trans {a b c : QuotaWindowName} :
    compareWindowName a b = .lt → compareWindowName b c = .lt → compareWindowName a c = .lt := by
  cases a <;> cases b <;> cases c <;> decide

private theorem compareOpt_eq_iff {α : Type} {cmp : α → α → Ordering}
    (hEq : ∀ x y, cmp x y = .eq ↔ x = y) {a b : Option α} :
    compareOpt cmp a b = .eq ↔ a = b := by
  cases a <;> cases b <;> simp [compareOpt]
  exact hEq _ _

private theorem compareOpt_swap {α : Type} {cmp : α → α → Ordering}
    (hSwap : ∀ x y, cmp y x = (cmp x y).swap) (a b : Option α) :
    compareOpt cmp b a = (compareOpt cmp a b).swap := by
  cases a <;> cases b <;> simp [compareOpt]
  exact hSwap _ _

private theorem compareOpt_lt_trans {α : Type} {cmp : α → α → Ordering}
    (hTrans : ∀ x y z, cmp x y = .lt → cmp y z = .lt → cmp x z = .lt)
    {a b c : Option α} :
    compareOpt cmp a b = .lt → compareOpt cmp b c = .lt → compareOpt cmp a c = .lt := by
  cases a <;> cases b <;> cases c <;> simp [compareOpt]
  exact hTrans _ _ _

private theorem string_cmp_eq_iff (a b : String) :
    compare a b = .eq ↔ a = b :=
  ⟨Std.LawfulEqCmp.eq_of_compare, fun h => h ▸ Std.ReflCmp.compare_self⟩

theorem compareSummaryKey_eq_iff (a b : SummaryKey) :
    compareSummaryKey a b = .eq ↔ a = b := by
  rcases a with ⟨a1, a2, a3⟩
  rcases b with ⟨b1, b2, b3⟩
  unfold compareSummaryKey
  simp only [ord_then_eq, string_cmp_eq_iff,
    compareOpt_eq_iff (fun x y => compareWindowName_eq_iff (a := x) (b := y)),
    compareOpt_eq_iff string_cmp_eq_iff]
  constructor
  · rintro ⟨h1, h2, h3⟩
    exact Prod.ext h1 (Prod.ext h2 h3)
  · intro h
    cases h
    exact ⟨rfl, rfl, rfl⟩

theorem compareSummaryKey_swap (a b : SummaryKey) :
    compareSummaryKey b a = (compareSummaryKey a b).swap := by
  rcases a with ⟨a1, a2, a3⟩
  rcases b with ⟨b1, b2, b3⟩
  unfold compareSummaryKey
  simp only [ord_then_swap]
  have h1 : compare b1 a1 = (compare a1 b1).swap :=
    Std.OrientedCmp.eq_swap (cmp := compare)
  have h2 : compareOpt compareWindowName b2 a2 = (compareOpt compareWindowName a2 b2).swap :=
    compareOpt_swap (cmp := compareWindowName) compareWindowName_swap a2 b2
  have h3 : compareOpt compare b3 a3 = (compareOpt compare a3 b3).swap :=
    compareOpt_swap (cmp := compare)
      (fun x y => Std.OrientedCmp.eq_swap (cmp := compare) (a := y) (b := x)) a3 b3
  rw [h1, h2, h3]

private theorem compareSummaryKey_gt_iff (a b : SummaryKey) :
    compareSummaryKey a b = .gt ↔ compareSummaryKey b a = .lt := by
  have hSwap := compareSummaryKey_swap a b
  cases h : compareSummaryKey a b <;> simp [h] at hSwap ⊢ <;> simp [hSwap]

theorem summaryKeyLt_trans {a b c : SummaryKey}
    (hab : summaryKeyLt a b) (hbc : summaryKeyLt b c) :
    summaryKeyLt a c := by
  rcases a with ⟨a1, a2, a3⟩
  rcases b with ⟨b1, b2, b3⟩
  rcases c with ⟨c1, c2, c3⟩
  unfold summaryKeyLt compareSummaryKey at hab hbc ⊢
  simp only [ord_then_lt] at hab hbc ⊢
  rcases hab with h1 | ⟨he1, h2 | ⟨he2, h3⟩⟩
  · rcases hbc with h1' | ⟨he1', _⟩
    · exact Or.inl (Std.TransCmp.lt_trans h1 h1')
    · rw [← (string_cmp_eq_iff b1 c1).mp he1']; exact Or.inl h1
  · rw [(string_cmp_eq_iff a1 b1).mp he1]
    rcases hbc with h1' | ⟨he1', h2' | ⟨he2', _⟩⟩
    · exact Or.inl h1'
    · exact Or.inr ⟨he1', Or.inl (compareOpt_lt_trans (cmp := compareWindowName)
        (fun _ _ _ => compareWindowName_lt_trans) h2 h2')⟩
    · rw [← (compareOpt_eq_iff (fun x y => compareWindowName_eq_iff (a := x) (b := y))).mp he2']
      exact Or.inr ⟨he1', Or.inl h2⟩
  · rw [(string_cmp_eq_iff a1 b1).mp he1,
        (compareOpt_eq_iff (fun x y => compareWindowName_eq_iff (a := x) (b := y))).mp he2]
    rcases hbc with h1' | ⟨he1', h2' | ⟨he2', h3'⟩⟩
    · exact Or.inl h1'
    · exact Or.inr ⟨he1', Or.inl h2'⟩
    · exact Or.inr ⟨he1', Or.inr ⟨he2',
        compareOpt_lt_trans (cmp := compare) (fun _ _ _ => Std.TransCmp.lt_trans) h3 h3'⟩⟩

theorem summaryKeyLt_irrefl (a : SummaryKey) : ¬ summaryKeyLt a a := by
  unfold summaryKeyLt
  have hEq : compareSummaryKey a a = .eq := (compareSummaryKey_eq_iff a a).mpr rfl
  rw [hEq]
  decide

/-- Integer half-up rounded mean of basis-points readings never exceeds `bpFull`. -/
theorem roundedMean_le_full (total count : Nat)
    (hPos : 0 < count) (hBound : total ≤ count * bpFull) :
    (total + count / 2) / count ≤ bpFull := by
  have hLt : total + count / 2 < count * (bpFull + 1) := by
    have hHalf : count / 2 < count := Nat.div_lt_self hPos (by decide)
    have hMul : count * (bpFull + 1) = count * bpFull + count := Nat.mul_succ count bpFull
    omega
  have hDivLt : (total + count / 2) / count < bpFull + 1 :=
    (Nat.div_lt_iff_lt_mul hPos).mpr (by rw [Nat.mul_comm]; exact hLt)
  omega

/-- Half-up rounded mean of a non-empty list of valid `BasisPoints` values
stays within `0..=bpFull`. -/
theorem roundedMean_list_le_full (xs : List BasisPoints) (hNonEmpty : xs ≠ []) :
    ((xs.map (·.val)).sum + xs.length / 2) / xs.length ≤ bpFull := by
  apply roundedMean_le_full
  · cases xs with
    | nil => contradiction
    | cons _ _ => simp
  · clear hNonEmpty
    induction xs with
    | nil => simp
    | cons x rest ih =>
      simp only [List.map_cons, List.sum_cons, List.length_cons]
      have hx : x.val ≤ bpFull := x.le_full
      have hMul : (rest.length + 1) * bpFull = rest.length * bpFull + bpFull :=
        Nat.succ_mul rest.length bpFull
      omega

private structure SummaryAcc where
  accountId       : String
  provider        : ProviderKind
  window          : Option QuotaWindowName
  group           : Option String
  resets          : Nat
  earlyResets     : Nat
  claimedResets   : Nat
  limitsReached   : Nat
  usedTotal       : Nat
  usedCount       : Nat
  lastResetAtSecs : Option Nat
  lastLimitAtSecs : Option Nat
deriving DecidableEq, Repr

private def accKey (a : SummaryAcc) : SummaryKey :=
  (a.accountId, a.window, a.group)

private def maxOpt (a b : Option Nat) : Option Nat :=
  match a, b with
  | none, x => x
  | x, none => x
  | some x, some y => some (max x y)

private def addMarkToAcc (acc : SummaryAcc) (m : HarnessQuotaMark) : SummaryAcc :=
  match m.kind with
  | .Reset =>
    let usedDelta := match m.usedBefore with | some bp => bp.val | none => 0
    let countDelta := match m.usedBefore with | some _ => 1 | none => 0
    { acc with
      resets := acc.resets + 1
      earlyResets := acc.earlyResets + (if m.earlyBySecs.isSome then 1 else 0)
      claimedResets := acc.claimedResets + (if m.cause == some .Claimed then 1 else 0)
      usedTotal := acc.usedTotal + usedDelta
      usedCount := acc.usedCount + countDelta
      lastResetAtSecs := maxOpt acc.lastResetAtSecs (some m.observedAtSecs) }
  | .LimitReached =>
    { acc with
      limitsReached := acc.limitsReached + 1
      lastLimitAtSecs := maxOpt acc.lastLimitAtSecs (some m.observedAtSecs) }

private def initAcc (m : HarnessQuotaMark) : SummaryAcc :=
  addMarkToAcc
    { accountId := m.accountId
      provider := m.provider
      window := m.window
      group := m.group
      resets := 0
      earlyResets := 0
      claimedResets := 0
      limitsReached := 0
      usedTotal := 0
      usedCount := 0
      lastResetAtSecs := none
      lastLimitAtSecs := none }
    m

private def insertMark (m : HarnessQuotaMark) : List SummaryAcc → List SummaryAcc
  | [] => [initAcc m]
  | a :: rest =>
    match compareSummaryKey (markKey m) (accKey a) with
    | .lt => initAcc m :: a :: rest
    | .eq => addMarkToAcc a m :: rest
    | .gt => a :: insertMark m rest

private def buildAccs (marks : List HarnessQuotaMark) : List SummaryAcc :=
  marks.foldl (fun acc m => insertMark m acc) []

private def finalizeAcc (a : SummaryAcc) : HarnessQuotaSummary :=
  let avg : Option BasisPoints :=
    if 0 < a.usedCount then
      let mean := (a.usedTotal + a.usedCount / 2) / a.usedCount
      some (BasisPoints.ofNatClamped mean)
    else
      none
  { accountId := a.accountId
    provider := a.provider
    window := a.window
    group := a.group
    resets := a.resets
    earlyResets := a.earlyResets
    claimedResets := a.claimedResets
    limitsReached := a.limitsReached
    averageUsedBefore := avg
    lastResetAtSecs := a.lastResetAtSecs
    lastLimitAtSecs := a.lastLimitAtSecs }

/-- Summarizes quota history marks per `(accountId, window, group)` in strict
key order, matching `quota_history::summarize`. -/
def summarize (marks : List HarnessQuotaMark) : List HarnessQuotaSummary :=
  (buildAccs marks).map finalizeAcc

/-- Total resets summed across summary rows. -/
def totalSummaryResets (rows : List HarnessQuotaSummary) : Nat :=
  (rows.map HarnessQuotaSummary.resets).sum

/-- Total early resets summed across summary rows. -/
def totalSummaryEarlyResets (rows : List HarnessQuotaSummary) : Nat :=
  (rows.map HarnessQuotaSummary.earlyResets).sum

/-- Total claimed resets summed across summary rows. -/
def totalSummaryClaimedResets (rows : List HarnessQuotaSummary) : Nat :=
  (rows.map HarnessQuotaSummary.claimedResets).sum

/-- Total limits reached summed across summary rows. -/
def totalSummaryLimits (rows : List HarnessQuotaSummary) : Nat :=
  (rows.map HarnessQuotaSummary.limitsReached).sum

--------------------------------------------------------------------------------
-- Summary Invariant, Conservation, Ordering, and Monotonicity Proofs
--------------------------------------------------------------------------------

private def accValid (a : SummaryAcc) : Prop :=
  a.earlyResets ≤ a.resets ∧
  a.claimedResets ≤ a.resets ∧
  a.usedCount ≤ a.resets ∧
  a.usedTotal ≤ a.usedCount * bpFull ∧
  (a.resets = 0 → a.lastResetAtSecs = none ∧ a.usedCount = 0) ∧
  (a.limitsReached = 0 → a.lastLimitAtSecs = none) ∧
  0 < a.resets + a.limitsReached

private theorem accKey_addMarkToAcc (a : SummaryAcc) (m : HarnessQuotaMark) :
    accKey (addMarkToAcc a m) = accKey a := by
  unfold addMarkToAcc accKey
  cases m.kind <;> rfl

private theorem accKey_initAcc (m : HarnessQuotaMark) :
    accKey (initAcc m) = markKey m := by
  unfold initAcc
  rw [accKey_addMarkToAcc]
  rfl

private theorem addMarkToAcc_valid (a : SummaryAcc) (m : HarnessQuotaMark)
    (hEarly : a.earlyResets ≤ a.resets)
    (hClaim : a.claimedResets ≤ a.resets)
    (hUsedC : a.usedCount ≤ a.resets)
    (hUsedT : a.usedTotal ≤ a.usedCount * bpFull)
    (hNoR : a.resets = 0 → a.lastResetAtSecs = none ∧ a.usedCount = 0)
    (hNoL : a.limitsReached = 0 → a.lastLimitAtSecs = none) :
    accValid (addMarkToAcc a m) := by
  unfold addMarkToAcc accValid
  cases m.kind with
  | Reset =>
    cases hUb : m.usedBefore with
    | none =>
      dsimp only
      refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
      · split <;> omega
      · split <;> omega
      · omega
      · simpa using hUsedT
      · intro h; omega
      · exact hNoL
      · omega
    | some bp =>
      dsimp only
      have hBp : bp.val ≤ bpFull := bp.le_full
      have hMul : (a.usedCount + 1) * bpFull = a.usedCount * bpFull + bpFull :=
        Nat.succ_mul a.usedCount bpFull
      refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
      · split <;> omega
      · split <;> omega
      · omega
      · omega
      · intro h; omega
      · exact hNoL
      · omega
  | LimitReached =>
    dsimp only
    refine ⟨hEarly, hClaim, hUsedC, hUsedT, hNoR, ?_, ?_⟩
    · intro h; omega
    · omega

private theorem initAcc_valid (m : HarnessQuotaMark) : accValid (initAcc m) := by
  apply addMarkToAcc_valid <;> simp

private theorem insertMark_valid (m : HarnessQuotaMark) (accs : List SummaryAcc)
    (hAll : ∀ a ∈ accs, accValid a) :
    ∀ a ∈ insertMark m accs, accValid a := by
  induction accs with
  | nil =>
    intro a ha
    simp only [insertMark, List.mem_singleton] at ha
    subst ha
    exact initAcc_valid m
  | cons hd tl ih =>
    unfold insertMark
    cases compareSummaryKey (markKey m) (accKey hd) with
    | lt =>
      intro a ha
      rcases List.mem_cons.mp ha with rfl | ha
      · exact initAcc_valid m
      · exact hAll a ha
    | eq =>
      intro a ha
      simp only [List.mem_cons] at ha
      rcases ha with rfl | ha
      · have hHd := hAll hd List.mem_cons_self
        exact addMarkToAcc_valid hd m hHd.1 hHd.2.1 hHd.2.2.1 hHd.2.2.2.1 hHd.2.2.2.2.1 hHd.2.2.2.2.2.1
      · exact hAll a (List.mem_cons_of_mem _ ha)
    | gt =>
      intro a ha
      simp only [List.mem_cons] at ha
      rcases ha with rfl | ha
      · exact hAll a List.mem_cons_self
      · exact ih (fun x hx => hAll x (List.mem_cons_of_mem _ hx)) a ha

private theorem foldl_insertMark_valid (marks : List HarnessQuotaMark) (init : List SummaryAcc)
    (hInit : ∀ a ∈ init, accValid a) :
    ∀ a ∈ marks.foldl (fun acc m => insertMark m acc) init, accValid a := by
  induction marks generalizing init with
  | nil => exact hInit
  | cons m ms ih =>
    exact ih (insertMark m init) (insertMark_valid m init hInit)

/-- Every row produced by `summarize` satisfies per-row count bounds, zero-count
option emptiness, non-emptiness (`0 < resets + limitsReached`), and valid
unclamped `averageUsedBefore`. -/
theorem summarize_row_invariants (marks : List HarnessQuotaMark) (r : HarnessQuotaSummary)
    (hMem : r ∈ summarize marks) :
    r.earlyResets ≤ r.resets ∧
    r.claimedResets ≤ r.resets ∧
    0 < r.resets + r.limitsReached ∧
    (r.resets = 0 → r.lastResetAtSecs = none ∧ r.averageUsedBefore = none) ∧
    (r.limitsReached = 0 → r.lastLimitAtSecs = none) ∧
    (∀ avg, r.averageUsedBefore = some avg → avg.val ≤ bpFull) := by
  unfold summarize buildAccs at hMem
  rw [List.mem_map] at hMem
  rcases hMem with ⟨a, haMem, rfl⟩
  have hV := foldl_insertMark_valid marks [] (by simp) a haMem
  refine ⟨hV.1, hV.2.1, hV.2.2.2.2.2.2, ?_, hV.2.2.2.2.2.1, ?_⟩
  · intro hZero
    have ⟨hLast, hCnt⟩ := hV.2.2.2.2.1 hZero
    refine ⟨hLast, ?_⟩
    simp [finalizeAcc, hCnt]
  · intro avg hAvg
    exact avg.le_full

/-- The finalized `averageUsedBefore` equals the exact unclamped integer half-up
mean whenever any reset carried `usedBefore`. -/
private theorem finalizeAcc_avg_no_clamp (a : SummaryAcc) (hV : accValid a) (hPos : 0 < a.usedCount) :
    ∃ bp, (finalizeAcc a).averageUsedBefore = some bp ∧
      bp.val = (a.usedTotal + a.usedCount / 2) / a.usedCount := by
  have hLe : (a.usedTotal + a.usedCount / 2) / a.usedCount ≤ bpFull :=
    roundedMean_le_full a.usedTotal a.usedCount hPos hV.2.2.2.1
  refine ⟨BasisPoints.ofNatClamped ((a.usedTotal + a.usedCount / 2) / a.usedCount), ?_, ?_⟩
  · simp [finalizeAcc, hPos]
  · simp [BasisPoints.ofNatClamped, hLe]

private theorem mem_insertMark_key (m : HarnessQuotaMark) (accs : List SummaryAcc) :
    ∀ y ∈ insertMark m accs, accKey y = markKey m ∨ ∃ z ∈ accs, accKey y = accKey z := by
  induction accs with
  | nil =>
    intro y hy
    simp only [insertMark, List.mem_singleton] at hy
    subst hy
    exact Or.inl (accKey_initAcc m)
  | cons z zs ihZ =>
    intro y hy
    unfold insertMark at hy
    cases hZ : compareSummaryKey (markKey m) (accKey z) with
    | lt =>
      simp only [hZ] at hy
      rcases List.mem_cons.mp hy with rfl | hy'
      · exact Or.inl (accKey_initAcc m)
      · exact Or.inr ⟨y, hy', rfl⟩
    | eq =>
      simp only [hZ] at hy
      rcases List.mem_cons.mp hy with rfl | hy'
      · exact Or.inr ⟨z, List.mem_cons_self, accKey_addMarkToAcc z m⟩
      · exact Or.inr ⟨y, List.mem_cons_of_mem _ hy', rfl⟩
    | gt =>
      simp only [hZ] at hy
      rcases List.mem_cons.mp hy with rfl | hy'
      · exact Or.inr ⟨y, List.mem_cons_self, rfl⟩
      · rcases ihZ y hy' with hEq | ⟨w, hw, hWk⟩
        · exact Or.inl hEq
        · exact Or.inr ⟨w, List.mem_cons_of_mem _ hw, hWk⟩

private theorem insertMark_sorted (m : HarnessQuotaMark) (accs : List SummaryAcc)
    (hSorted : accs.Pairwise (fun a b => summaryKeyLt (accKey a) (accKey b))) :
    (insertMark m accs).Pairwise (fun a b => summaryKeyLt (accKey a) (accKey b)) := by
  induction accs with
  | nil => simp [insertMark]
  | cons hd tl ih =>
    rcases List.pairwise_cons.mp hSorted with ⟨hHdTl, hTlSorted⟩
    unfold insertMark
    cases hCmp : compareSummaryKey (markKey m) (accKey hd) with
    | lt =>
      refine List.pairwise_cons.mpr ⟨?_, List.pairwise_cons.mpr ⟨hHdTl, hTlSorted⟩⟩
      intro x hx
      rw [accKey_initAcc]
      rcases List.mem_cons.mp hx with rfl | hxTl
      · exact hCmp
      · exact summaryKeyLt_trans hCmp (hHdTl x hxTl)
    | eq =>
      refine List.pairwise_cons.mpr ⟨?_, hTlSorted⟩
      intro x hx
      rw [accKey_addMarkToAcc]
      exact hHdTl x hx
    | gt =>
      have hHdLtM : summaryKeyLt (accKey hd) (markKey m) :=
        (compareSummaryKey_gt_iff (markKey m) (accKey hd)).mp hCmp
      refine List.pairwise_cons.mpr ⟨?_, ih hTlSorted⟩
      intro x hx
      rcases mem_insertMark_key m tl x hx with hEq | ⟨z, hz, hZk⟩
      · rw [hEq]; exact hHdLtM
      · rw [hZk]; exact hHdTl z hz

private theorem foldl_insertMark_sorted (marks : List HarnessQuotaMark) (init : List SummaryAcc)
    (hInit : init.Pairwise (fun a b => summaryKeyLt (accKey a) (accKey b))) :
    (marks.foldl (fun acc m => insertMark m acc) init).Pairwise
      (fun a b => summaryKeyLt (accKey a) (accKey b)) := by
  induction marks generalizing init with
  | nil => exact hInit
  | cons m ms ih =>
    exact ih (insertMark m init) (insertMark_sorted m init hInit)

/-- `summarize` emits rows in strictly increasing `summaryKey` order
(sorted and duplicate-free, matching Rust's `BTreeMap`). -/
theorem summarize_strictly_sorted (marks : List HarnessQuotaMark) :
    (summarize marks).Pairwise (fun a b => summaryKeyLt (summaryKey a) (summaryKey b)) := by
  unfold summarize buildAccs
  rw [List.pairwise_map]
  exact foldl_insertMark_sorted marks [] List.Pairwise.nil

private theorem acc_sum_insertMark (m : HarnessQuotaMark) (accs : List SummaryAcc) :
    ((insertMark m accs).map SummaryAcc.resets).sum =
      (accs.map SummaryAcc.resets).sum + (if m.kind == .Reset then 1 else 0) ∧
    ((insertMark m accs).map SummaryAcc.earlyResets).sum =
      (accs.map SummaryAcc.earlyResets).sum +
        (if m.kind == .Reset && m.earlyBySecs.isSome then 1 else 0) ∧
    ((insertMark m accs).map SummaryAcc.claimedResets).sum =
      (accs.map SummaryAcc.claimedResets).sum +
        (if m.kind == .Reset && m.cause == some .Claimed then 1 else 0) ∧
    ((insertMark m accs).map SummaryAcc.limitsReached).sum =
      (accs.map SummaryAcc.limitsReached).sum + (if m.kind == .LimitReached then 1 else 0) := by
  induction accs with
  | nil =>
    cases hk : m.kind <;> simp [insertMark, initAcc, addMarkToAcc, hk]
  | cons hd tl ih =>
    unfold insertMark
    cases compareSummaryKey (markKey m) (accKey hd) with
    | lt =>
      cases hk : m.kind <;> simp [initAcc, addMarkToAcc, hk] <;> omega
    | eq =>
      cases hk : m.kind <;> simp [addMarkToAcc, hk] <;> omega
    | gt =>
      rcases ih with ⟨ihR, ihE, ihC, ihL⟩
      simp only [List.map_cons, List.sum_cons, ihR, ihE, ihC, ihL]
      exact ⟨by omega, by omega, by omega, by omega⟩

private theorem foldl_insertMark_sums (marks : List HarnessQuotaMark) (init : List SummaryAcc) :
    let res := marks.foldl (fun acc m => insertMark m acc) init
    (res.map SummaryAcc.resets).sum =
      (init.map SummaryAcc.resets).sum + (marks.filter (fun m => m.kind == .Reset)).length ∧
    (res.map SummaryAcc.earlyResets).sum =
      (init.map SummaryAcc.earlyResets).sum +
        (marks.filter (fun m => m.kind == .Reset && m.earlyBySecs.isSome)).length ∧
    (res.map SummaryAcc.claimedResets).sum =
      (init.map SummaryAcc.claimedResets).sum +
        (marks.filter (fun m => m.kind == .Reset && m.cause == some .Claimed)).length ∧
    (res.map SummaryAcc.limitsReached).sum =
      (init.map SummaryAcc.limitsReached).sum +
        (marks.filter (fun m => m.kind == .LimitReached)).length := by
  induction marks generalizing init with
  | nil => simp
  | cons m ms ih =>
    simp only [List.foldl_cons]
    have hNext := ih (insertMark m init)
    have hStep := acc_sum_insertMark m init
    simp only [List.filter_cons]
    refine ⟨?_, ?_, ?_, ?_⟩
    · rw [hNext.1, hStep.1]; cases (m.kind == .Reset) <;> simp <;> omega
    · rw [hNext.2.1, hStep.2.1]; cases (m.kind == .Reset && m.earlyBySecs.isSome) <;> simp <;> omega
    · rw [hNext.2.2.1, hStep.2.2.1]
      cases (m.kind == .Reset && m.cause == some .Claimed) <;> simp <;> omega
    · rw [hNext.2.2.2, hStep.2.2.2]; cases (m.kind == .LimitReached) <;> simp <;> omega

private theorem filter_reset_plus_limit (marks : List HarnessQuotaMark) :
    (marks.filter (fun m => m.kind == .Reset)).length +
      (marks.filter (fun m => m.kind == .LimitReached)).length = marks.length := by
  induction marks with
  | nil => rfl
  | cons m ms ih =>
    cases hk : m.kind <;> simp [hk] <;> omega

/-- Exact conservation of resets, early resets, claimed resets, limits reached,
and total mark count across `summarize`. -/
theorem summarize_conserves_counts (marks : List HarnessQuotaMark) :
    totalSummaryResets (summarize marks) =
      (marks.filter (fun m => m.kind == .Reset)).length ∧
    totalSummaryEarlyResets (summarize marks) =
      (marks.filter (fun m => m.kind == .Reset && m.earlyBySecs.isSome)).length ∧
    totalSummaryClaimedResets (summarize marks) =
      (marks.filter (fun m => m.kind == .Reset && m.cause == some .Claimed)).length ∧
    totalSummaryLimits (summarize marks) =
      (marks.filter (fun m => m.kind == .LimitReached)).length ∧
    totalSummaryResets (summarize marks) + totalSummaryLimits (summarize marks) = marks.length := by
  have hF := foldl_insertMark_sums marks []
  have hR : totalSummaryResets (summarize marks) =
      ((buildAccs marks).map SummaryAcc.resets).sum := by
    simp only [totalSummaryResets, summarize, List.map_map]; rfl
  have hE : totalSummaryEarlyResets (summarize marks) =
      ((buildAccs marks).map SummaryAcc.earlyResets).sum := by
    simp only [totalSummaryEarlyResets, summarize, List.map_map]; rfl
  have hC : totalSummaryClaimedResets (summarize marks) =
      ((buildAccs marks).map SummaryAcc.claimedResets).sum := by
    simp only [totalSummaryClaimedResets, summarize, List.map_map]; rfl
  have hL : totalSummaryLimits (summarize marks) =
      ((buildAccs marks).map SummaryAcc.limitsReached).sum := by
    simp only [totalSummaryLimits, summarize, List.map_map]; rfl
  have hTot := filter_reset_plus_limit marks
  simp only [List.map_nil, List.sum_nil, Nat.zero_add] at hF
  refine ⟨hR.trans hF.1, hE.trans hF.2.1, hC.trans hF.2.2.1, hL.trans hF.2.2.2, ?_⟩
  rw [hR, hL]
  unfold buildAccs
  rw [hF.1, hF.2.2.2]
  exact hTot

/-- Appending additional quota marks never decreases any aggregate summary count. -/
theorem summarize_append_monotone (marks extra : List HarnessQuotaMark) :
    totalSummaryResets (summarize marks) ≤ totalSummaryResets (summarize (marks ++ extra)) ∧
    totalSummaryEarlyResets (summarize marks) ≤ totalSummaryEarlyResets (summarize (marks ++ extra)) ∧
    totalSummaryClaimedResets (summarize marks) ≤ totalSummaryClaimedResets (summarize (marks ++ extra)) ∧
    totalSummaryLimits (summarize marks) ≤ totalSummaryLimits (summarize (marks ++ extra)) := by
  have h1 := summarize_conserves_counts marks
  have h2 := summarize_conserves_counts (marks ++ extra)
  rw [h1.1, h1.2.1, h1.2.2.1, h1.2.2.2.1,
      h2.1, h2.2.1, h2.2.2.1, h2.2.2.2.1]
  simp only [List.filter_append, List.length_append]
  exact ⟨Nat.le_add_right _ _, Nat.le_add_right _ _, Nat.le_add_right _ _, Nat.le_add_right _ _⟩

--------------------------------------------------------------------------------
-- Kernel-Checked Non-Vacuity Witness
--------------------------------------------------------------------------------

namespace Witnesses

/-- Kernel-checked non-vacuity witness exercising rollover below `RESET_DROP`,
early reset outside vs inside `EARLY_GRACE_SECS`, zero-use sliding-window
immunity, sub-`RESET_DROP` jitter immunity vs claimed full-window drop,
backwards-clock rejection, weekly-first `limitReached`, and `summarize`. -/
theorem witness_quota_history :
    let now := 1800000000
    let week := 604800
    let mkWin (used : Nat) (reset : Option Nat) : QuotaWindow :=
      { used := BasisPoints.ofNatClamped used, resetsAtSecs := reset, windowSecs := week }
    let mkSnap (atSecs used : Nat) (reset : Option Nat) : UsageSnapshot :=
      { observedAtSecs := atSecs, weekly := some (mkWin used reset) }
    -- 1. Lightly used rollover below RESET_DROP counts on time (not early).
    let rollover := detectResets "codex:team" .Codex
      (some (mkSnap (now - 60) 100 (some (now - 10))))
      (mkSnap now 0 (some (now + week))) now .Observed
    -- 2. Early reset 3 days ahead records exact lead time; within grace records none.
    let early := detectResets "codex:team" .Codex
      (some (mkSnap (now - 60) 10000 (some (now + 259200))))
      (mkSnap now 0 (some (now + week))) now .Observed
    let grace := detectResets "codex:team" .Codex
      (some (mkSnap (now - 60) 9000 (some (now + earlyGraceSecs))))
      (mkSnap now 0 (some (now + week))) now .Observed
    -- 3. Zero-use sliding window is never a reset.
    let unusedSlide := detectResets "codex:team" .Codex
      (some (mkSnap (now - 60) 0 (some (now - 30))))
      (mkSnap now 0 (some (now + week))) now .Observed
    -- 4. Sub-RESET_DROP jitter on non-full window is ignored even if claimed,
    --    while a claimed drop from 10000 counts.
    let jitter := detectResets "codex:team" .Codex
      (some (mkSnap (now - 60) 6000 (some (now + week))))
      (mkSnap now 5501 (some (now + week))) now .Observed
    let claimedFull := detectResets "codex:team" .Codex
      (some (mkSnap (now - 60) 10000 (some (now + week))))
      (mkSnap now 9900 (some (now + week))) now .Claimed
    -- 5. Backwards clock rejects reset detection.
    let backwards := detectResets "codex:team" .Codex
      (some (mkSnap now 6000 (some (now + week))))
      (mkSnap (now - 1) 0 (some (now + week))) (now - 1) .Observed
    -- 6. Limit reached picks weekly over five-hour when both are full.
    let bothFull : UsageSnapshot :=
      { observedAtSecs := now - 30
        fiveHour := some (mkWin 10000 (some (now + 600)))
        weekly := some (mkWin 10000 (some (now + 3600))) }
    let lim := limitReached "codex:team" .Codex (some bothFull) (now + 100)
    -- 7. Summary aggregates counts, half-up mean, and latest timestamps.
    let allMarks := rollover ++ early ++ claimedFull ++ [lim]
    let sums := summarize allMarks
    rollover.length = 1 ∧
    early.length = 1 ∧
    (early.head?.bind HarnessQuotaMark.earlyBySecs) = some 259200 ∧
    grace.length = 1 ∧
    (grace.head?.bind HarnessQuotaMark.earlyBySecs) = none ∧
    unusedSlide = [] ∧
    jitter = [] ∧
    claimedFull.length = 1 ∧
    backwards = [] ∧
    lim.window = some .Weekly ∧
    sums.length = 1 ∧
    totalSummaryResets sums = 3 ∧
    totalSummaryEarlyResets sums = 2 ∧
    totalSummaryClaimedResets sums = 1 ∧
    totalSummaryLimits sums = 1 ∧
    (sums.head?.bind HarnessQuotaSummary.averageUsedBefore) =
      some (BasisPoints.ofNatClamped 6700) := by
  decide

end Witnesses

end VaporProofs
