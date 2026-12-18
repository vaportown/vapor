import VaporProofs.Lease

namespace VaporProofs

/-- Project the local deadline onto the public clock only after testing
membership. An undated window can block through the final second. -/
def meterDeadline (a : AccountEntry) (blocked : Bool) : Option Nat :=
  if blocked then some (min (2 ^ 64 - 1) (meterEnd a)) else none

/-- Compare two fixed readings. The observer may use the reading and whether
it blocks, but cannot consult the clock independently. -/
def firstMeterDifference {α : Type} [DecidableEq α] (observe : AccountEntry → Bool → α)
    (a b : AccountEntry) : Option Nat :=
  [0, a.observedAtSecs, b.observedAtSecs, meterEnd a, meterEnd b].filter
    (fun t => decide (t < 2 ^ 64 ∧
      observe a (accountLimited a t) ≠ observe b (accountLimited b t))) |>.min?

/-- The first reported difference is exact across the whole clock for the
interval model. Sampling Rust at these times gives only pointwise evidence. -/
theorem meter_first_difference {α : Type} [DecidableEq α] (observe : AccountEntry → Bool → α)
    (a b : AccountEntry) (t : Nat) :
    (∃ d, firstMeterDifference observe a b = some d ∧ d ≤ t) ↔
    ∃ u, u ≤ t ∧ u < 2 ^ 64 ∧ observe a (accountLimited a u) ≠ observe b (accountLimited b u) := by
  let changed := fun u => observe a (accountLimited a u) ≠ observe b (accountLimited b u)
  let points := [0, a.observedAtSecs, b.observedAtSecs, meterEnd a, meterEnd b]
  let hits := points.filter (fun u => decide (u < 2 ^ 64 ∧ changed u))
  change (∃ d, hits.min? = some d ∧ d ≤ t) ↔ ∃ u, u ≤ t ∧ u < 2 ^ 64 ∧ changed u
  constructor
  · rintro ⟨d, first, le⟩
    exact ⟨d, le, of_decide_eq_true (List.mem_filter.mp (List.min?_mem first)).2⟩
  · have hit : ∀ u, u < 2 ^ 64 → changed u → ∃ d, d ∈ hits ∧ d ≤ u := by
      intro u
      induction u with
      | zero =>
        intro _ ne
        exact ⟨0, List.mem_filter.mpr ⟨by simp [points], by simp [ne]⟩, Nat.le_refl _⟩
      | succ u ih =>
        intro le ne
        by_cases h : u + 1 ∈ points
        · exact ⟨_, List.mem_filter.mpr ⟨h, decide_eq_true ⟨by omega, ne⟩⟩, Nat.le_refl _⟩
        · -- Away from a boundary both answers agree with the preceding second.
          simp only [points, List.mem_cons, List.not_mem_nil] at h
          have ha : accountLimited a u = accountLimited a (u + 1) := by
            rw [Bool.eq_iff_iff, meter_interval, meter_interval]
            omega
          have hb : accountLimited b u = accountLimited b (u + 1) := by
            rw [Bool.eq_iff_iff, meter_interval, meter_interval]
            omega
          obtain ⟨d, mem, before⟩ := ih (by omega) (by simpa only [changed, ha, hb] using ne)
          exact ⟨d, mem, by omega⟩
    rintro ⟨u, le, fit, ne⟩
    obtain ⟨d, mem, before⟩ := hit u fit ne
    cases h : hits.min? with
    | none => simp [List.min?_eq_none_iff.mp h] at mem
    | some m =>
      have earliest := (List.min?_eq_some_iff.mp h).2 d mem
      exact ⟨m, rfl, by omega⟩

namespace Witnesses

private def fullGroup (reset : Option Nat) : QuotaGroup :=
  (none, some ⟨.full, reset, 604800⟩)

private def reading (atSecs : Nat) (groups : List QuotaGroup) : AccountEntry :=
  { id := "meter", provider := .Antigravity, observedAtSecs := atSecs, groups }

-- spec[ref routing.explain.output] The harness and the Gemini pool have
-- different deadlines before they have different admission answers.
theorem witness_meter_differences :
    let gemini := fullGroup (some 4600)
    let other := fullGroup (some 1060)
    let whole := reading 1000 [gemini, other]
    let family := reading 1000 [gemini]
    let last := 2 ^ 64 - 1
    firstMeterDifference meterDeadline whole family = some 1000 ∧
    firstMeterDifference (fun _ blocked => blocked) whole family = some 1060 ∧
    firstMeterDifference meterDeadline whole (reading 1000 [other, gemini]) = none ∧
    firstMeterDifference meterDeadline (reading (last - 900) [fullGroup (some last)])
      (reading (last - 900) [fullGroup none]) = some last := by decide

end Witnesses
end VaporProofs
