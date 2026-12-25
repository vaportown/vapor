/-!
# Vapor Pool Ranking Formalization

Formalizes the order in which Vapor uses logins, matching `crates/vapor-core/src/ranking.rs`:
exact integer basis points (`0..10000`), the scheduled reset of a login, and the four-field
pool ranking key (`RankKey`). Proves that `rankLe` forms a deterministic total order, that
the executable comparator `compareRankKey` implements `rankLt` and equality, that a login
whose five-hour limit is nearly full goes last, and that among the others the one that
resets soonest goes first.
-/

namespace VaporProofs

/-- Maximum basis-points value (100.00%). -/
def bpFull : Nat := 10000

/-- 5-hour demotion threshold in basis points (90.00%). -/
def bpNinetyPercent : Nat := 9000

/-- Exact integer basis-points usage in `0..=10000`. -/
structure BasisPoints where
  val : Nat
  le_full : val ≤ bpFull
deriving DecidableEq, Repr

namespace BasisPoints

def zero : BasisPoints := ⟨0, by decide⟩
def full : BasisPoints := ⟨bpFull, Nat.le_refl _⟩
def ninetyPercent : BasisPoints := ⟨bpNinetyPercent, by decide⟩

/-- Clamp an arbitrary `Nat` into `0..=10000` basis points. -/
def ofNatClamped (n : Nat) : BasisPoints :=
  if h : n ≤ bpFull then ⟨n, h⟩ else full

/-- Remaining capacity in basis points (`10000 - val`). -/
def remaining (bp : BasisPoints) : Nat :=
  bpFull - bp.val

/-- Whether a 5-hour usage reading triggers demotion (`>= 9000` bp). -/
def isDemoted (fiveHourUsed : BasisPoints) : Bool :=
  decide (fiveHourUsed.val ≥ bpNinetyPercent)

theorem isDemoted_false_of_lt {bp : BasisPoints} (h : bp.val < bpNinetyPercent) :
    bp.isDemoted = false := by
  simp [isDemoted, Nat.not_le.mpr h]

theorem isDemoted_true_of_ge {bp : BasisPoints} (h : bp.val ≥ bpNinetyPercent) :
    bp.isDemoted = true := by
  simp [isDemoted, h]

end BasisPoints

/-- Rolling quota window usage sample. -/
structure QuotaWindow where
  used         : BasisPoints
  resetsAtSecs : Option Nat
  windowSecs   : Nat
deriving DecidableEq, Repr

/-- Whether at most a tenth of a five-hour limit is left, matching
`ranking.rs::is_five_hour_demoted`. Once its reset has passed, the limit is empty. -/
def fiveHourDemoted (fiveHour : Option QuotaWindow) (nowSecs : Nat) : Bool :=
  fiveHour.any fun w =>
    w.used.isDemoted && w.resetsAtSecs.all fun reset => decide (nowSecs < reset)

theorem fiveHourDemoted_expired (w : QuotaWindow) (reset nowSecs : Nat)
    (h : w.resetsAtSecs = some reset) (hExp : reset ≤ nowSecs) :
    fiveHourDemoted (some w) nowSecs = false := by
  simp [fiveHourDemoted, h, Nat.not_lt.mpr hExp]

/-- The next reset that a login has scheduled, in the order of `ranking.rs::rank_key`: its
week's, or its five-hour limit's when it has no week. A reset that has passed schedules
nothing. -/
def scheduledReset (fiveHour weekly : Option QuotaWindow) (nowSecs : Nat) : Option Nat :=
  match (weekly.or fiveHour).bind QuotaWindow.resetsAtSecs with
  | none => none
  | some reset => if nowSecs < reset then some reset else none

theorem scheduledReset_no_reset (fiveHour : Option QuotaWindow) (w : QuotaWindow)
    (nowSecs : Nat) (h : w.resetsAtSecs = none) :
    scheduledReset fiveHour (some w) nowSecs = none := by
  simp [scheduledReset, h]

theorem scheduledReset_expired (fiveHour : Option QuotaWindow) (w : QuotaWindow)
    (reset nowSecs : Nat) (h : w.resetsAtSecs = some reset) (hExp : reset ≤ nowSecs) :
    scheduledReset fiveHour (some w) nowSecs = none := by
  simp [scheduledReset, h, Nat.not_lt.mpr hExp]

theorem scheduledReset_active (fiveHour : Option QuotaWindow) (w : QuotaWindow)
    (reset nowSecs : Nat) (h : w.resetsAtSecs = some reset) (hAhead : nowSecs < reset) :
    scheduledReset fiveHour (some w) nowSecs = some reset := by
  simp [scheduledReset, h, hAhead]

/-- A login without a week goes by its five-hour limit. -/
theorem scheduledReset_without_week (five : QuotaWindow) (nowSecs : Nat) :
    scheduledReset (some five) none nowSecs = scheduledReset none (some five) nowSecs := rfl

/-- The place of a login in the order, matching `crates/vapor-core/src/ranking.rs::RankKey`.

Ordering priority (smaller key is preferred):
1. `demoted = false` before `demoted = true` (`fiveHourDemoted`)
2. A login with a scheduled reset before one without
3. A sooner reset before a later one
4. Lexicographic `accountId` tie-break (`compare a b = .lt`)
-/
structure RankKey where
  demoted      : Bool
  unscheduled  : Bool
  resetsAtSecs : Nat
  accountId    : String
deriving DecidableEq, Repr

/-- Compute the full `RankKey` from optional 5-hour and weekly quota windows,
matching `crates/vapor-core/src/ranking.rs::rank_key`. -/
def computeRankKey (fiveHour weekly : Option QuotaWindow) (nowSecs : Nat)
    (accountId : String) : RankKey :=
  { demoted := fiveHourDemoted fiveHour nowSecs
    unscheduled := (scheduledReset fiveHour weekly nowSecs).isNone
    resetsAtSecs := (scheduledReset fiveHour weekly nowSecs).getD 0
    accountId := accountId }

/-- Strict ranking order: `rankLt a b` means account `a` ranks strictly ahead of `b`. -/
def rankLt (a b : RankKey) : Prop :=
  (a.demoted = false ∧ b.demoted = true) ∨
  (a.demoted = b.demoted ∧ a.unscheduled = false ∧ b.unscheduled = true) ∨
  (a.demoted = b.demoted ∧ a.unscheduled = b.unscheduled ∧ a.resetsAtSecs < b.resetsAtSecs) ∨
  (a.demoted = b.demoted ∧ a.unscheduled = b.unscheduled ∧ a.resetsAtSecs = b.resetsAtSecs ∧
    compare a.accountId b.accountId = Ordering.lt)

/-- Non-strict total ranking order: `rankLe a b` means `a` ranks ahead of or equal to `b`. -/
def rankLe (a b : RankKey) : Prop :=
  rankLt a b ∨ a = b

/-- Executable comparator implementing the four-level `RankKey` order. -/
def compareRankKey (a b : RankKey) : Ordering :=
  (compare a.demoted b.demoted).then
    ((compare a.unscheduled b.unscheduled).then
      ((compare a.resetsAtSecs b.resetsAtSecs).then
        (compare a.accountId b.accountId)))

private theorem ordering_then_eq_lt {o1 o2 : Ordering} :
    o1.then o2 = .lt ↔ o1 = .lt ∨ (o1 = .eq ∧ o2 = .lt) := by
  cases o1 <;> cases o2 <;> decide

private theorem ordering_then_eq_eq {o1 o2 : Ordering} :
    o1.then o2 = .eq ↔ o1 = .eq ∧ o2 = .eq := by
  cases o1 <;> cases o2 <;> decide

private theorem ordering_then_swap {o1 o2 : Ordering} :
    (o1.then o2).swap = o1.swap.then o2.swap := by
  cases o1 <;> cases o2 <;> rfl

private theorem bool_compare_lt_iff {a b : Bool} :
    compare a b = .lt ↔ (a = false ∧ b = true) := by
  cases a <;> cases b <;> decide

private theorem bool_compare_eq_iff {a b : Bool} :
    compare a b = .eq ↔ a = b := by
  cases a <;> cases b <;> decide

private theorem nat_compare_lt_iff {a b : Nat} :
    compare a b = .lt ↔ a < b := by
  simp only [compare, compareOfLessAndEq]
  by_cases h1 : a < b
  · simp [h1]
  · by_cases h2 : a = b <;> simp [h1, h2]

private theorem nat_compare_eq_iff {a b : Nat} :
    compare a b = .eq ↔ a = b := by
  simp only [compare, compareOfLessAndEq]
  by_cases h1 : a < b
  · have hne : a ≠ b := Nat.ne_of_lt h1
    simp [h1, hne]
  · by_cases h2 : a = b <;> simp [h1, h2]

private theorem string_compare_eq_iff {a b : String} :
    compare a b = .eq ↔ a = b :=
  ⟨Std.LawfulEqCmp.eq_of_compare, fun h => h ▸ Std.ReflCmp.compare_self⟩

/-- `compareRankKey a b = .lt` agrees with `rankLt a b`. -/
theorem compareRankKey_lt_iff (a b : RankKey) :
    compareRankKey a b = .lt ↔ rankLt a b := by
  unfold compareRankKey rankLt
  simp only [ordering_then_eq_lt, bool_compare_lt_iff, bool_compare_eq_iff,
    nat_compare_lt_iff, nat_compare_eq_iff]
  constructor
  · intro h
    rcases h with h1 | ⟨hd, h2⟩
    · exact Or.inl h1
    · rcases h2 with hsched | ⟨hu, h3⟩
      · exact Or.inr (Or.inl ⟨hd, hsched⟩)
      · rcases h3 with hsooner | ⟨hr, hid⟩
        · exact Or.inr (Or.inr (Or.inl ⟨hd, hu, hsooner⟩))
        · exact Or.inr (Or.inr (Or.inr ⟨hd, hu, hr, hid⟩))
  · intro h
    rcases h with h1 | ⟨hd, hsched⟩ | ⟨hd, hu, hsooner⟩ | ⟨hd, hu, hr, hid⟩
    · exact Or.inl h1
    · exact Or.inr ⟨hd, Or.inl hsched⟩
    · exact Or.inr ⟨hd, Or.inr ⟨hu, Or.inl hsooner⟩⟩
    · exact Or.inr ⟨hd, Or.inr ⟨hu, Or.inr ⟨hr, hid⟩⟩⟩

/-- `compareRankKey a b = .eq` holds if and only if `a = b`. -/
theorem compareRankKey_eq_iff (a b : RankKey) :
    compareRankKey a b = .eq ↔ a = b := by
  unfold compareRankKey
  simp only [ordering_then_eq_eq, bool_compare_eq_iff, nat_compare_eq_iff,
    string_compare_eq_iff]
  constructor
  · rintro ⟨hd, hu, hr, hid⟩
    cases a; cases b
    simp only at hd hu hr hid
    subst hd hu hr hid
    rfl
  · rintro rfl
    exact ⟨rfl, rfl, rfl, rfl⟩

/-- Swapping arguments inverts `compareRankKey`. -/
theorem compareRankKey_swap (a b : RankKey) :
    compareRankKey b a = (compareRankKey a b).swap := by
  unfold compareRankKey
  simp only [ordering_then_swap]
  rw [Std.OrientedCmp.eq_swap (cmp := compare) (a := b.demoted) (b := a.demoted),
      Std.OrientedCmp.eq_swap (cmp := compare) (a := b.unscheduled) (b := a.unscheduled),
      Std.OrientedCmp.eq_swap (cmp := compare) (a := b.resetsAtSecs) (b := a.resetsAtSecs),
      Std.OrientedCmp.eq_swap (cmp := compare) (a := b.accountId) (b := a.accountId)]

theorem rankLt_irrefl (a : RankKey) : ¬ rankLt a a := by
  rw [← compareRankKey_lt_iff]
  have hEq : compareRankKey a a = .eq := (compareRankKey_eq_iff a a).mpr rfl
  rw [hEq]
  decide

private theorem then_lt_trans {oAB1 oBC1 oAC1 oAB2 oBC2 oAC2 : Ordering}
    (h1_lt : oAB1 = .lt → oBC1 = .lt → oAC1 = .lt)
    (h1_eq_l : oAB1 = .eq → oAC1 = oBC1)
    (h1_eq_r : oBC1 = .eq → oAC1 = oAB1)
    (h2_lt : oAB2 = .lt → oBC2 = .lt → oAC2 = .lt)
    (hab : oAB1.then oAB2 = .lt)
    (hbc : oBC1.then oBC2 = .lt) :
    oAC1.then oAC2 = .lt := by
  rw [ordering_then_eq_lt] at hab hbc ⊢
  rcases hab with hab1 | ⟨hab_eq, hab2⟩
  · rcases hbc with hbc1 | ⟨hbc_eq, _⟩
    · exact Or.inl (h1_lt hab1 hbc1)
    · rw [h1_eq_r hbc_eq]; exact Or.inl hab1
  · rcases hbc with hbc1 | ⟨hbc_eq, hbc2⟩
    · rw [h1_eq_l hab_eq]; exact Or.inl hbc1
    · rw [h1_eq_l hab_eq]
      exact Or.inr ⟨hbc_eq, h2_lt hab2 hbc2⟩

private theorem cmp_eq_left {α : Type} [Ord α] [Std.LawfulEqCmp (compare (α := α))]
    {x y z : α} (hxy : compare x y = .eq) : compare x z = compare y z := by
  have heq : x = y := Std.LawfulEqCmp.eq_of_compare hxy
  subst heq
  rfl

private theorem cmp_eq_right {α : Type} [Ord α] [Std.LawfulEqCmp (compare (α := α))]
    {x y z : α} (hyz : compare y z = .eq) : compare x z = compare x y := by
  have heq : y = z := Std.LawfulEqCmp.eq_of_compare hyz
  subst heq
  rfl

theorem rankLt_trans {a b c : RankKey} (hab : rankLt a b) (hbc : rankLt b c) :
    rankLt a c := by
  rw [← compareRankKey_lt_iff] at hab hbc ⊢
  unfold compareRankKey at hab hbc ⊢
  refine then_lt_trans
    (fun h1 h2 => Std.TransCmp.lt_trans h1 h2) cmp_eq_left cmp_eq_right ?_ hab hbc
  intro hab2 hbc2
  refine then_lt_trans
    (fun h1 h2 => Std.TransCmp.lt_trans h1 h2) cmp_eq_left cmp_eq_right ?_ hab2 hbc2
  intro hab3 hbc3
  exact then_lt_trans
    (fun h1 h2 => Std.TransCmp.lt_trans h1 h2) cmp_eq_left cmp_eq_right
    (fun h1 h2 => Std.TransCmp.lt_trans h1 h2) hab3 hbc3

theorem rankLt_asymm {a b : RankKey} (hab : rankLt a b) (hba : rankLt b a) : False :=
  rankLt_irrefl a (rankLt_trans hab hba)

/-- Reflexivity of `rankLe`. -/
theorem rankLe_refl (a : RankKey) : rankLe a a :=
  Or.inr rfl

/-- Transitivity of `rankLe`. -/
theorem rankLe_trans {a b c : RankKey} (hab : rankLe a b) (hbc : rankLe b c) :
    rankLe a c := by
  rcases hab with hlt1 | rfl
  · rcases hbc with hlt2 | rfl
    · exact Or.inl (rankLt_trans hlt1 hlt2)
    · exact Or.inl hlt1
  · exact hbc

/-- Antisymmetry of `rankLe` (guarantees deterministic tie-breaking). -/
theorem rankLe_antisymm {a b : RankKey} (hab : rankLe a b) (hba : rankLe b a) :
    a = b := by
  rcases hab with hlt1 | rfl
  · rcases hba with hlt2 | heq
    · exact False.elim (rankLt_asymm hlt1 hlt2)
    · exact heq.symm
  · rfl

/-- Totality of `rankLe` (every pair of `RankKey`s is comparable). -/
theorem rankLe_total (a b : RankKey) : rankLe a b ∨ rankLe b a := by
  match h : compareRankKey a b with
  | .lt => exact Or.inl (Or.inl ((compareRankKey_lt_iff a b).mp h))
  | .eq => exact Or.inl (Or.inr ((compareRankKey_eq_iff a b).mp h))
  | .gt =>
    have hSwap : compareRankKey b a = .lt := by
      rw [compareRankKey_swap, h]; rfl
    exact Or.inr (Or.inl ((compareRankKey_lt_iff b a).mp hSwap))

/-- Executable boolean `rankLe` predicate (`compareRankKey a b != .gt`). -/
def rankLeBool (a b : RankKey) : Bool :=
  compareRankKey a b != .gt

theorem rankLeBool_iff (a b : RankKey) :
    rankLeBool a b = true ↔ rankLe a b := by
  unfold rankLeBool rankLe
  match h : compareRankKey a b with
  | .lt =>
    simp [← compareRankKey_lt_iff, h]
  | .eq =>
    simp [← compareRankKey_eq_iff, h]
  | .gt =>
    simp only [bne_self_eq_false, Bool.false_eq_true, false_iff, not_or]
    refine ⟨?_, ?_⟩
    · intro hlt
      rw [← compareRankKey_lt_iff, h] at hlt
      cases hlt
    · intro heq
      rw [← compareRankKey_eq_iff, h] at heq
      cases heq

/-- Any login with 5-hour usage `< 9000` bp, with five hours that are over, or without a
5-hour reading strictly outranks any login with 5-hour usage `>= 9000` bp in five hours that
go on, regardless of their weeks, resets, and IDs. -/
theorem demoted_always_after_healthy
    (five1 five2 week1 week2 : Option QuotaWindow) (nowSecs : Nat) (id1 id2 : String)
    (hHealthy : ∀ w, five1 = some w → w.used.val < bpNinetyPercent ∨
      ∃ reset, w.resetsAtSecs = some reset ∧ reset ≤ nowSecs)
    (hDemoted : ∃ w, five2 = some w ∧ w.used.val ≥ bpNinetyPercent ∧
      ∀ reset, w.resetsAtSecs = some reset → nowSecs < reset) :
    rankLt (computeRankKey five1 week1 nowSecs id1)
      (computeRankKey five2 week2 nowSecs id2) := by
  apply Or.inl
  constructor
  · cases five1 with
    | none => rfl
    | some w =>
      rcases hHealthy w rfl with hRoom | ⟨reset, hReset, hOver⟩
      · simp [computeRankKey, fiveHourDemoted, BasisPoints.isDemoted_false_of_lt hRoom]
      · exact fiveHourDemoted_expired w reset nowSecs hReset hOver
  · rcases hDemoted with ⟨w, rfl, hFull, hAhead⟩
    cases hReset : w.resetsAtSecs with
    | none =>
      simp [computeRankKey, fiveHourDemoted, BasisPoints.isDemoted_true_of_ge hFull, hReset]
    | some reset =>
      simp [computeRankKey, fiveHourDemoted, BasisPoints.isDemoted_true_of_ge hFull, hReset,
        hAhead reset hReset]

/-- At equal demotion, a login with a scheduled reset strictly outranks one without,
regardless of ID: only its allowance expires. -/
theorem scheduled_before_unscheduled
    (five1 five2 week1 week2 : Option QuotaWindow) (nowSecs reset : Nat) (id1 id2 : String)
    (hDemotion : (computeRankKey five1 week1 nowSecs id1).demoted =
      (computeRankKey five2 week2 nowSecs id2).demoted)
    (h1 : scheduledReset five1 week1 nowSecs = some reset)
    (h2 : scheduledReset five2 week2 nowSecs = none) :
    rankLt (computeRankKey five1 week1 nowSecs id1)
      (computeRankKey five2 week2 nowSecs id2) := by
  refine Or.inr (Or.inl ⟨hDemotion, ?_, ?_⟩)
  · simp [computeRankKey, h1]
  · simp [computeRankKey, h2]

/-- At equal demotion, the login that resets sooner strictly outranks the one that resets
later, regardless of ID and of what is left in either: its allowance expires first. -/
theorem sooner_reset_first
    (five1 five2 week1 week2 : Option QuotaWindow) (nowSecs reset1 reset2 : Nat)
    (id1 id2 : String)
    (hDemotion : (computeRankKey five1 week1 nowSecs id1).demoted =
      (computeRankKey five2 week2 nowSecs id2).demoted)
    (h1 : scheduledReset five1 week1 nowSecs = some reset1)
    (h2 : scheduledReset five2 week2 nowSecs = some reset2)
    (hSooner : reset1 < reset2) :
    rankLt (computeRankKey five1 week1 nowSecs id1)
      (computeRankKey five2 week2 nowSecs id2) := by
  refine Or.inr (Or.inr (Or.inl ⟨hDemotion, ?_, ?_⟩))
  · simp [computeRankKey, h1, h2]
  · simpa [computeRankKey, h1, h2] using hSooner

end VaporProofs
