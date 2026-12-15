/-!
# Vapor Pool Ranking Formalization

Formalizes Vapor's exact integer basis-points (`0..10000`) quota projection
(`projectWindow`) and six-field pool ranking key (`RankKey`), matching
`crates/vapor-core/src/ranking.rs`. Proves that `rankLe` forms a deterministic
total order, that the executable comparator `compareRankKey` implements `rankLt`
and equality, and that healthy 5-hour windows, `Spare` bands, lower active load,
and higher remaining quota strictly dominate lower-priority tie-breakers.
-/

namespace VaporProofs

/-- Maximum basis-points value (100.00%). -/
def bpFull : Nat := 10000

/-- 5-hour demotion threshold in basis points (90.00%). -/
def bpNinetyPercent : Nat := 9000

/-- Weekly frontier eligibility threshold in basis points (80.00%). -/
def bpEightyPercent : Nat := 8000

/-- Fixed-point scaling factor (`10^12`) for exact integer spare-per-hour scoring. -/
def scoreScale : Int := 1000000000000

/-- Seconds per hour (`3600`). -/
def secsPerHour : Int := 3600

/-- Exact integer basis-points usage in `0..=10000`. -/
structure BasisPoints where
  val : Nat
  le_full : val ≤ bpFull
deriving DecidableEq, Repr

namespace BasisPoints

def zero : BasisPoints := ⟨0, by decide⟩
def full : BasisPoints := ⟨bpFull, Nat.le_refl _⟩
def ninetyPercent : BasisPoints := ⟨bpNinetyPercent, by decide⟩
def eightyPercent : BasisPoints := ⟨bpEightyPercent, by decide⟩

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

/-- Weekly quota pacing band, ordered from most preferred (`Spare`) to least (`Short`). -/
inductive QuotaBand where
  | Spare
  | Unknown
  | Even
  | Short
deriving DecidableEq, Repr

namespace QuotaBand

/-- Numeric priority rank of a `QuotaBand` (smaller ranks ahead). -/
def rank : QuotaBand → Nat
  | .Spare   => 0
  | .Unknown => 1
  | .Even    => 2
  | .Short   => 3

theorem rank_injective {a b : QuotaBand} (h : a.rank = b.rank) : a = b := by
  cases a <;> cases b <;> simp [rank] at h ⊢

theorem spare_rank_lt {b : QuotaBand} (h : b ≠ QuotaBand.Spare) :
    QuotaBand.Spare.rank < b.rank := by
  cases b with
  | Spare => exact absurd rfl h
  | Unknown => decide
  | Even => decide
  | Short => decide

end QuotaBand

/-- Projected pacing band, load-adjusted integer score, and remaining basis points. -/
structure WindowProjection where
  band         : QuotaBand
  spareScore   : Int
  remainingBps : Nat
deriving DecidableEq, Repr

/-- Exact integer window projection matching `ranking.rs::project_window`.
Uses truncating integer division (`Int.tdiv`) to match Rust `i128` `/` semantics
across both positive spare rates and negative deficit rates. -/
def projectWindow (w : QuotaWindow) (nowSecs activeSessions : Nat) : WindowProjection :=
  let remainingBps := w.used.remaining
  match w.resetsAtSecs with
  | none => { band := .Unknown, spareScore := 0, remainingBps := remainingBps }
  | some resetsAt =>
    if w.windowSecs == 0 then
      { band := .Unknown, spareScore := 0, remainingBps := remainingBps }
    else if resetsAt ≤ nowSecs then
      { band := .Unknown, spareScore := 0, remainingBps := 0 }
    else
      let windowSecs := w.windowSecs
      let secsLeft := Nat.min (resetsAt - nowSecs) windowSecs
      let lhs := remainingBps * windowSecs
      let rhs := bpFull * secsLeft
      let band : QuotaBand :=
        if lhs > rhs then .Spare
        else if lhs == rhs then .Even
        else .Short
      let load : Int := (activeSessions : Int) + 1
      let secsLeftEff : Int := (Nat.max secsLeft 1 : Nat)
      let expectedRemainingScaled : Int :=
        Int.tdiv ((bpFull : Int) * scoreScale * (secsLeft : Int)) (windowSecs : Int)
      let spareScaled : Int :=
        (remainingBps : Int) * scoreScale - expectedRemainingScaled
      let score : Int :=
        match band with
        | .Spare => Int.tdiv (spareScaled * secsPerHour) (secsLeftEff * load)
        | .Even | .Unknown => 0
        | .Short => (Int.tdiv (spareScaled * secsPerHour) secsLeftEff) * load
      { band := band, spareScore := score, remainingBps := remainingBps }

theorem projectWindow_no_reset (w : QuotaWindow) (nowSecs activeSessions : Nat)
    (h : w.resetsAtSecs = none) :
    projectWindow w nowSecs activeSessions =
      { band := .Unknown, spareScore := 0, remainingBps := w.used.remaining } := by
  simp [projectWindow, h]

theorem projectWindow_zero_window (w : QuotaWindow) (nowSecs activeSessions : Nat)
    (h : w.windowSecs = 0) :
    (projectWindow w nowSecs activeSessions).band = .Unknown ∧
    (projectWindow w nowSecs activeSessions).spareScore = 0 := by
  cases hReset : w.resetsAtSecs <;> simp [projectWindow, hReset, h]

theorem projectWindow_expired (w : QuotaWindow) (resetsAt nowSecs activeSessions : Nat)
    (hReset : w.resetsAtSecs = some resetsAt) (hWin : w.windowSecs ≠ 0)
    (hExp : resetsAt ≤ nowSecs) :
    projectWindow w nowSecs activeSessions =
      { band := .Unknown, spareScore := 0, remainingBps := 0 } := by
  have hWinFalse : (w.windowSecs == 0) = false := beq_false_of_ne hWin
  simp [projectWindow, hReset, hWinFalse, hExp]

theorem projectWindow_spare_iff (w : QuotaWindow) (resetsAt nowSecs activeSessions : Nat)
    (hReset : w.resetsAtSecs = some resetsAt) (hWin : w.windowSecs ≠ 0)
    (hActive : nowSecs < resetsAt) :
    (projectWindow w nowSecs activeSessions).band = .Spare ↔
      bpFull * Nat.min (resetsAt - nowSecs) w.windowSecs < w.used.remaining * w.windowSecs := by
  have hWinFalse : (w.windowSecs == 0) = false := beq_false_of_ne hWin
  have hNotExp : ¬ (resetsAt ≤ nowSecs) := Nat.not_le_of_gt hActive
  simp only [projectWindow, hReset, hWinFalse, Bool.false_eq_true, ↓reduceIte, hNotExp, gt_iff_lt]
  by_cases hLt : bpFull * Nat.min (resetsAt - nowSecs) w.windowSecs < w.used.remaining * w.windowSecs
  · simp [hLt]
  · simp only [hLt, ↓reduceIte, iff_false]
    by_cases hEq : w.used.remaining * w.windowSecs == bpFull * Nat.min (resetsAt - nowSecs) w.windowSecs
    · simp [hEq]
    · simp [hEq]

/-- Canonical deterministic six-field ranking key for a pooled account,
matching `crates/vapor-core/src/ranking.rs::RankKey`.

Ordering priority (smaller key is preferred):
1. `demoted = false` before `demoted = true` (5h usage `< 9000` bp before `>= 9000` bp)
2. `band` in order `Spare < Unknown < Even < Short`
3. Higher `score` ranks ahead of lower `score`
4. Fewer `activeSessions` ranks ahead of more `activeSessions`
5. Higher `remainingBps` ranks ahead of lower `remainingBps`
6. Lexicographic `accountId` tie-break (`compare a b = .lt`)
-/
structure RankKey where
  demoted        : Bool
  band           : QuotaBand
  score          : Int
  activeSessions : Nat
  remainingBps   : Nat
  accountId      : String
deriving DecidableEq, Repr

/-- Construct a `RankKey` directly from its six fields and a 5-hour `BasisPoints` reading. -/
def mkRankKey (fiveHourUsed : BasisPoints) (band : QuotaBand) (score : Int)
    (activeSessions remainingBps : Nat) (accountId : String) : RankKey :=
  { demoted := fiveHourUsed.isDemoted
    band := band
    score := score
    activeSessions := activeSessions
    remainingBps := remainingBps
    accountId := accountId }

/-- Compute the full `RankKey` from optional 5-hour and weekly quota windows,
matching `crates/vapor-core/src/ranking.rs::rank_key`. -/
def computeRankKey (fiveHour weekly : Option QuotaWindow)
    (nowSecs activeSessions : Nat) (accountId : String) : RankKey :=
  let demoted := match fiveHour with
    | some w => w.used.isDemoted
    | none => false
  let primary := match weekly with
    | some w => some w
    | none => fiveHour
  let proj : WindowProjection := match primary with
    | some w => projectWindow w nowSecs activeSessions
    | none => { band := .Unknown, spareScore := 0, remainingBps := 0 }
  { demoted := demoted
    band := proj.band
    score := proj.spareScore
    activeSessions := activeSessions
    remainingBps := proj.remainingBps
    accountId := accountId }

/-- Strict ranking order: `rankLt a b` means account `a` ranks strictly ahead of `b`. -/
def rankLt (a b : RankKey) : Prop :=
  (a.demoted = false ∧ b.demoted = true) ∨
  (a.demoted = b.demoted ∧ a.band.rank < b.band.rank) ∨
  (a.demoted = b.demoted ∧ a.band = b.band ∧ b.score < a.score) ∨
  (a.demoted = b.demoted ∧ a.band = b.band ∧ a.score = b.score ∧
    a.activeSessions < b.activeSessions) ∨
  (a.demoted = b.demoted ∧ a.band = b.band ∧ a.score = b.score ∧
    a.activeSessions = b.activeSessions ∧ b.remainingBps < a.remainingBps) ∨
  (a.demoted = b.demoted ∧ a.band = b.band ∧ a.score = b.score ∧
    a.activeSessions = b.activeSessions ∧ a.remainingBps = b.remainingBps ∧
    compare a.accountId b.accountId = Ordering.lt)

/-- Non-strict total ranking order: `rankLe a b` means `a` ranks ahead of or equal to `b`. -/
def rankLe (a b : RankKey) : Prop :=
  rankLt a b ∨ a = b

/-- Executable comparator implementing the six-level `RankKey` order. -/
def compareRankKey (a b : RankKey) : Ordering :=
  (compare a.demoted b.demoted).then
    ((compare a.band.rank b.band.rank).then
      ((compare b.score a.score).then
        ((compare a.activeSessions b.activeSessions).then
          ((compare b.remainingBps a.remainingBps).then
            (compare a.accountId b.accountId)))))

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

private theorem int_compare_lt_iff {a b : Int} :
    compare a b = .lt ↔ a < b := by
  simp only [compare, compareOfLessAndEq]
  by_cases h1 : a < b
  · simp [h1]
  · by_cases h2 : a = b <;> simp [h1, h2]

private theorem int_compare_eq_iff {a b : Int} :
    compare a b = .eq ↔ a = b := by
  simp only [compare, compareOfLessAndEq]
  by_cases h1 : a < b
  · have hne : a ≠ b := Int.ne_of_lt h1
    simp [h1, hne]
  · by_cases h2 : a = b <;> simp [h1, h2]

private theorem string_compare_eq_iff {a b : String} :
    compare a b = .eq ↔ a = b :=
  ⟨Std.LawfulEqCmp.eq_of_compare, fun h => h ▸ Std.ReflCmp.compare_self⟩

private theorem band_rank_eq_iff {a b : QuotaBand} :
    a.rank = b.rank ↔ a = b :=
  ⟨QuotaBand.rank_injective, fun h => h ▸ rfl⟩

/-- `compareRankKey a b = .lt` agrees with `rankLt a b`. -/
theorem compareRankKey_lt_iff (a b : RankKey) :
    compareRankKey a b = .lt ↔ rankLt a b := by
  unfold compareRankKey rankLt
  simp only [ordering_then_eq_lt, bool_compare_lt_iff, bool_compare_eq_iff,
    nat_compare_lt_iff, nat_compare_eq_iff, int_compare_lt_iff, int_compare_eq_iff,
    band_rank_eq_iff]
  constructor
  · intro h
    rcases h with h1 | ⟨hd, h2⟩
    · exact Or.inl h1
    · rcases h2 with hband | ⟨hb, h3⟩
      · exact Or.inr (Or.inl ⟨hd, hband⟩)
      · rcases h3 with hscore | ⟨hs, h4⟩
        · exact Or.inr (Or.inr (Or.inl ⟨hd, hb, hscore⟩))
        · rcases h4 with hact | ⟨ha, h5⟩
          · exact Or.inr (Or.inr (Or.inr (Or.inl ⟨hd, hb, hs.symm, hact⟩)))
          · rcases h5 with hrem | ⟨hr, hid⟩
            · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ⟨hd, hb, hs.symm, ha, hrem⟩))))
            · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr ⟨hd, hb, hs.symm, ha, hr.symm, hid⟩))))
  · intro h
    rcases h with h1 | ⟨hd, hband⟩ | ⟨hd, hb, hscore⟩ | ⟨hd, hb, hs, hact⟩ |
        ⟨hd, hb, hs, ha, hrem⟩ | ⟨hd, hb, hs, ha, hr, hid⟩
    · exact Or.inl h1
    · exact Or.inr ⟨hd, Or.inl hband⟩
    · exact Or.inr ⟨hd, Or.inr ⟨hb, Or.inl hscore⟩⟩
    · exact Or.inr ⟨hd, Or.inr ⟨hb, Or.inr ⟨hs.symm, Or.inl hact⟩⟩⟩
    · exact Or.inr ⟨hd, Or.inr ⟨hb, Or.inr ⟨hs.symm, Or.inr ⟨ha, Or.inl hrem⟩⟩⟩⟩
    · exact Or.inr ⟨hd, Or.inr ⟨hb, Or.inr ⟨hs.symm, Or.inr ⟨ha, Or.inr ⟨hr.symm, hid⟩⟩⟩⟩⟩

/-- `compareRankKey a b = .eq` holds if and only if `a = b`. -/
theorem compareRankKey_eq_iff (a b : RankKey) :
    compareRankKey a b = .eq ↔ a = b := by
  unfold compareRankKey
  simp only [ordering_then_eq_eq, bool_compare_eq_iff, int_compare_eq_iff,
    nat_compare_eq_iff, band_rank_eq_iff, string_compare_eq_iff]
  constructor
  · rintro ⟨hd, hb, hs, ha, hr, hid⟩
    cases a; cases b
    simp only at hd hb hs ha hr hid
    subst hd hb ha hid
    have hs' := hs.symm
    have hr' := hr.symm
    subst hs' hr'
    rfl
  · rintro rfl
    exact ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩

/-- Swapping arguments inverts `compareRankKey`. -/
theorem compareRankKey_swap (a b : RankKey) :
    compareRankKey b a = (compareRankKey a b).swap := by
  unfold compareRankKey
  simp only [ordering_then_swap]
  rw [Std.OrientedCmp.eq_swap (cmp := compare) (a := b.demoted) (b := a.demoted),
      Std.OrientedCmp.eq_swap (cmp := compare) (a := b.band.rank) (b := a.band.rank),
      Std.OrientedCmp.eq_swap (cmp := compare) (a := a.score) (b := b.score),
      Std.OrientedCmp.eq_swap (cmp := compare) (a := b.activeSessions) (b := a.activeSessions),
      Std.OrientedCmp.eq_swap (cmp := compare) (a := a.remainingBps) (b := b.remainingBps),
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
  refine then_lt_trans
    (fun h1 h2 => Std.TransCmp.lt_trans h2 h1)
    (fun h => cmp_eq_right h)
    (fun h => cmp_eq_left h)
    ?_ hab3 hbc3
  intro hab4 hbc4
  refine then_lt_trans
    (fun h1 h2 => Std.TransCmp.lt_trans h1 h2) cmp_eq_left cmp_eq_right ?_ hab4 hbc4
  intro hab5 hbc5
  refine then_lt_trans
    (fun h1 h2 => Std.TransCmp.lt_trans h2 h1)
    (fun h => cmp_eq_right h)
    (fun h => cmp_eq_left h)
    (fun h1 h2 => Std.TransCmp.lt_trans h1 h2) hab5 hbc5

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

/-- Any account with 5-hour usage `< 9000` bp strictly outranks any account with
5-hour usage `>= 9000` bp, regardless of band, score, load, remaining quota, or ID. -/
theorem demoted_always_after_healthy
    (healthyUsed demotedUsed : BasisPoints)
    (hHealthy : healthyUsed.val < bpNinetyPercent)
    (hDemoted : demotedUsed.val ≥ bpNinetyPercent)
    (b1 b2 : QuotaBand) (s1 s2 : Int) (act1 act2 rem1 rem2 : Nat) (id1 id2 : String) :
    rankLt
      (mkRankKey healthyUsed b1 s1 act1 rem1 id1)
      (mkRankKey demotedUsed b2 s2 act2 rem2 id2) := by
  apply Or.inl
  exact ⟨BasisPoints.isDemoted_false_of_lt hHealthy, BasisPoints.isDemoted_true_of_ge hDemoted⟩

/-- Among non-demoted accounts, `Spare` strictly outranks `Unknown`, `Even`, and
`Short`, regardless of score, active load, remaining quota, or account ID. -/
theorem spare_beats_short
    (u1 u2 : BasisPoints)
    (h1 : u1.val < bpNinetyPercent)
    (h2 : u2.val < bpNinetyPercent)
    (otherBand : QuotaBand) (hOther : otherBand ≠ QuotaBand.Spare)
    (s1 s2 : Int) (act1 act2 rem1 rem2 : Nat) (id1 id2 : String) :
    rankLt
      (mkRankKey u1 QuotaBand.Spare s1 act1 rem1 id1)
      (mkRankKey u2 otherBand s2 act2 rem2 id2) := by
  apply Or.inr
  apply Or.inl
  refine ⟨?_, QuotaBand.spare_rank_lt hOther⟩
  simp [mkRankKey, BasisPoints.isDemoted_false_of_lt h1, BasisPoints.isDemoted_false_of_lt h2]

/-- At equal demotion, quota band, and pacing score, fewer active sessions strictly
outranks more active sessions, regardless of remaining basis points or account ID. -/
theorem lower_load_breaks_score_ties
    (d : Bool) (band : QuotaBand) (score : Int)
    (act1 act2 : Nat) (hLoad : act1 < act2)
    (rem1 rem2 : Nat) (id1 id2 : String) :
    rankLt
      { demoted := d, band := band, score := score,
        activeSessions := act1, remainingBps := rem1, accountId := id1 }
      { demoted := d, band := band, score := score,
        activeSessions := act2, remainingBps := rem2, accountId := id2 } := by
  exact Or.inr (Or.inr (Or.inr (Or.inl ⟨rfl, rfl, rfl, hLoad⟩)))

/-- At equal demotion, quota band, pacing score, and active load, higher remaining
basis points strictly outranks lower remaining basis points, regardless of account ID. -/
theorem higher_remaining_breaks_load_ties
    (d : Bool) (band : QuotaBand) (score : Int) (act : Nat)
    (rem1 rem2 : Nat) (hRem : rem2 < rem1)
    (id1 id2 : String) :
    rankLt
      { demoted := d, band := band, score := score,
        activeSessions := act, remainingBps := rem1, accountId := id1 }
      { demoted := d, band := band, score := score,
        activeSessions := act, remainingBps := rem2, accountId := id2 } := by
  exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ⟨rfl, rfl, rfl, rfl, hRem⟩))))

end VaporProofs
