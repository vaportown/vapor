---------------------------- MODULE ExclusiveSlot ----------------------------
(*
 * Copyright 2026 XTE Industries LLC
 * SPDX-License-Identifier: FSL-1.1-MIT
 *
 * Formal TLA+ specification of host-exclusive login slot switching (such as
 * Antigravity) on a single host. Models multiple named local logins sharing
 * one host slot alongside a legacy unnamed alias, explicit slot states
 * ("Active", "Parked", "Switching"), active session leases, the drain
 * admission gate, preflight/sign-out/sign-in switch phases, and daemon
 * restart recovery.
 *
 * Matches the planner in `crates/vapor-core/src/exclusive_slot.rs`, owner
 * resolution in `crates/vapor-providers/src/antigravity.rs`, switch
 * coordination in `crates/vapord/src/slot_switch.rs`, and startup cleanup
 * in `crates/vapord/src/state.rs::load_for_host`.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    NamedLogins,    \* Finite set of named local logins (e.g., {"a1", "a2"})
    LegacyAlias,    \* Legacy unnamed alias beside NamedLogins (e.g., "legacy")
    Sessions,       \* Finite set of local session IDs (e.g., {"s1", "s2"})
    MaxRestarts,    \* Upper bound on daemon restarts for liveness checking
    MaxFailures,    \* Upper bound on transient switch failures for liveness checking
    Flaw            \* "none", "switch_while_leased", "alias_leak",
                    \* "drain_starve", or "restart_stuck_switching"

AllLogins == NamedLogins \cup {LegacyAlias}
SlotStates == {"Active", "Parked", "Switching"}
ReadinessStates == {"Ready", "Exhausted", "Held", "SignedOut"}
None == "none"

VARIABLES
    slot_state,     \* [NamedLogins -> SlotStates]
    readiness,      \* [NamedLogins -> ReadinessStates]
    leases,         \* [Sessions -> AllLogins \cup {None}]
    switch_from,    \* NamedLogins \cup {None}: previous active login during switch
    switch_target,  \* NamedLogins \cup {None}: target login during switch
    signed_out,     \* BOOLEAN: TRUE after driver.sign_out() runs in current switch
    switch_guard,   \* BOOLEAN: TRUE while in-memory SlotSwitchGuard is held
    restarts_left,  \* 0..MaxRestarts
    failures_left   \* 0..MaxFailures

vars == <<
    slot_state,
    readiness,
    leases,
    switch_from,
    switch_target,
    signed_out,
    switch_guard,
    restarts_left,
    failures_left
>>

-----------------------------------------------------------------------------
(* Helper Operators *)

ActiveLogins == {a \in NamedLogins : slot_state[a] = "Active"}
SwitchingLogins == {a \in NamedLogins : slot_state[a] = "Switching"}
AnySwitching == SwitchingLogins # {}

\* Matches `antigravity.rs::native_owner` and `exclusive_slot.rs::active_member`:
\* beside named logins, LegacyAlias is never the active owner, and any
\* Switching login or duplicate Active login vetoes ownership.
ActiveOwner ==
    IF ~AnySwitching /\ Cardinality(ActiveLogins) = 1
    THEN CHOOSE a \in ActiveLogins : TRUE
    ELSE None

ActiveLeaseCount == Cardinality({s \in Sessions : leases[s] # None})

ReadyStandby(a) ==
    a \in NamedLogins /\ slot_state[a] = "Parked" /\ readiness[a] = "Ready"

\* A held active login stays signed in without switching away (`slot_on_hold`).
CanSwitchAway ==
    IF ActiveOwner = None
    THEN TRUE
    ELSE readiness[ActiveOwner] \in {"Exhausted", "SignedOut"}

-----------------------------------------------------------------------------
(* Initial State *)

Init ==
    /\ \E init_active \in NamedLogins :
        slot_state = [a \in NamedLogins |-> IF a = init_active THEN "Active" ELSE "Parked"]
    /\ readiness = [a \in NamedLogins |-> "Ready"]
    /\ leases = [s \in Sessions |-> None]
    /\ switch_from = None
    /\ switch_target = None
    /\ signed_out = FALSE
    /\ switch_guard = FALSE
    /\ restarts_left = MaxRestarts
    /\ failures_left = MaxFailures

-----------------------------------------------------------------------------
(* Actions *)

\* Acquire a lease for idle session `s` against login `a`.
\* Under Flaw = "none", only the single ActiveOwner with Ready readiness may
\* receive a lease, and never during Switching or on LegacyAlias.
\* Under Flaw = "alias_leak", LegacyAlias leaks through a naive missing-facet
\* check (`slot.is_none_or(|s| s == Active)`).
\* Under Flaw = "drain_starve", the drain admission gate fails to block new
\* leases on an exhausted active login.
AcquireLease(s, a) ==
    /\ s \in Sessions
    /\ leases[s] = None
    /\ ~AnySwitching
    /\ \/ (/\ a = ActiveOwner
           /\ a # None
           /\ IF Flaw = "drain_starve"
              THEN readiness[a] \in {"Ready", "Exhausted"}
              ELSE readiness[a] = "Ready")
       \/ (/\ Flaw = "alias_leak"
           /\ a = LegacyAlias)
    /\ leases' = [leases EXCEPT ![s] = a]
    /\ UNCHANGED <<
        slot_state, readiness, switch_from, switch_target,
        signed_out, switch_guard, restarts_left, failures_left
       >>

\* An active session finishes its turn or its lease TTL expires.
ReleaseOrExpireLease(s) ==
    /\ s \in Sessions
    /\ leases[s] # None
    /\ leases' = [leases EXCEPT ![s] = None]
    /\ UNCHANGED <<
        slot_state, readiness, switch_from, switch_target,
        signed_out, switch_guard, restarts_left, failures_left
       >>

\* Quota on login `a` reaches 100% (or session reports a usage limit).
MarkExhausted(a) ==
    /\ a \in NamedLogins
    /\ slot_state[a] # "Switching"
    /\ readiness[a] = "Ready"
    /\ readiness' = [readiness EXCEPT ![a] = "Exhausted"]
    /\ UNCHANGED <<
        slot_state, leases, switch_from, switch_target,
        signed_out, switch_guard, restarts_left, failures_left
       >>

\* Quota window on login `a` resets.
QuotaReset(a) ==
    /\ a \in NamedLogins
    /\ slot_state[a] # "Switching"
    /\ readiness[a] = "Exhausted"
    /\ readiness' = [readiness EXCEPT ![a] = "Ready"]
    /\ UNCHANGED <<
        slot_state, leases, switch_from, switch_target,
        signed_out, switch_guard, restarts_left, failures_left
       >>

\* Person places or lifts a hold on login `a`.
SetHold(a) ==
    /\ a \in NamedLogins
    /\ slot_state[a] # "Switching"
    /\ readiness[a] \in {"Ready", "Exhausted"}
    /\ readiness' = [readiness EXCEPT ![a] = "Held"]
    /\ UNCHANGED <<
        slot_state, leases, switch_from, switch_target,
        signed_out, switch_guard, restarts_left, failures_left
       >>

LiftHold(a) ==
    /\ a \in NamedLogins
    /\ slot_state[a] # "Switching"
    /\ readiness[a] = "Held"
    /\ readiness' = [readiness EXCEPT ![a] = "Ready"]
    /\ UNCHANGED <<
        slot_state, leases, switch_from, switch_target,
        signed_out, switch_guard, restarts_left, failures_left
       >>

\* Begin switching the host slot to parked ready standby `t` (`SlotSwitchPlan::SwitchTo`).
\* Marks both the previous owner (if any) and `t` as "Switching" under the ledger lock
\* after verifying zero active leases (`slot_switch.rs`).
BeginSwitch(t) ==
    /\ t \in NamedLogins
    /\ ~switch_guard
    /\ ~AnySwitching
    /\ CanSwitchAway
    /\ ReadyStandby(t)
    /\ (Flaw = "switch_while_leased" \/ ActiveLeaseCount = 0)
    /\ switch_guard' = TRUE
    /\ switch_from' = ActiveOwner
    /\ switch_target' = t
    /\ signed_out' = FALSE
    /\ slot_state' =
        [a \in NamedLogins |->
            IF a = t \/ a = ActiveOwner THEN "Switching" ELSE slot_state[a]]
    /\ UNCHANGED <<readiness, leases, restarts_left, failures_left>>

\* Browser preflight passed; driver signs out the previous host login.
SignOut ==
    /\ switch_guard
    /\ ~signed_out
    /\ signed_out' = TRUE
    /\ UNCHANGED <<
        slot_state, readiness, leases, switch_from, switch_target,
        switch_guard, restarts_left, failures_left
       >>

\* Preflight failed before sign-out; restore previous owner and target (`slot_switch.rs`).
AbortSwitchBeforeSignOut ==
    /\ switch_guard
    /\ ~signed_out
    /\ failures_left > 0
    /\ failures_left' = failures_left - 1
    /\ slot_state' =
        [a \in NamedLogins |->
            IF a = switch_from THEN "Active"
            ELSE IF a = switch_target THEN "Parked"
            ELSE slot_state[a]]
    /\ switch_guard' = FALSE
    /\ switch_from' = None
    /\ switch_target' = None
    /\ signed_out' = FALSE
    /\ UNCHANGED <<readiness, leases, restarts_left>>

\* Browser sign-in succeeded and verified; activate target and park all peers.
CompleteSwitch ==
    /\ switch_guard
    /\ signed_out
    /\ slot_state' =
        [a \in NamedLogins |-> IF a = switch_target THEN "Active" ELSE "Parked"]
    /\ readiness' =
        [readiness EXCEPT ![switch_target] = IF @ = "Held" THEN "Held" ELSE "Ready"]
    /\ switch_guard' = FALSE
    /\ switch_from' = None
    /\ switch_target' = None
    /\ signed_out' = FALSE
    /\ UNCHANGED <<leases, restarts_left, failures_left>>

\* Sign-in failed after sign-out ran; park both logins and mark previous SignedOut.
FailSwitchAfterSignOut ==
    /\ switch_guard
    /\ signed_out
    /\ failures_left > 0
    /\ failures_left' = failures_left - 1
    /\ slot_state' =
        [a \in NamedLogins |->
            IF a = switch_from \/ a = switch_target THEN "Parked" ELSE slot_state[a]]
    /\ readiness' =
        IF switch_from # None /\ readiness[switch_from] # "Held"
        THEN [readiness EXCEPT ![switch_from] = "SignedOut"]
        ELSE readiness
    /\ switch_guard' = FALSE
    /\ switch_from' = None
    /\ switch_target' = None
    /\ signed_out' = FALSE
    /\ UNCHANGED <<leases, restarts_left>>

\* Daemon crashes and reloads persisted pool state (`state.rs::load_for_host`).
\* Startup resets any persisted "Switching" login to "Parked" and clears the
\* in-memory switch guard while preserving unexpired leases.
DaemonRestart ==
    /\ restarts_left > 0
    /\ restarts_left' = restarts_left - 1
    /\ switch_guard' = FALSE
    /\ switch_from' = None
    /\ switch_target' = None
    /\ signed_out' = FALSE
    /\ slot_state' =
        IF Flaw = "restart_stuck_switching"
        THEN slot_state
        ELSE [a \in NamedLogins |->
            IF slot_state[a] = "Switching" THEN "Parked" ELSE slot_state[a]]
    /\ UNCHANGED <<readiness, leases, failures_left>>

-----------------------------------------------------------------------------
(* Next-state relation and Specification *)

Next ==
    \/ \E s \in Sessions, a \in AllLogins : AcquireLease(s, a)
    \/ \E s \in Sessions : ReleaseOrExpireLease(s)
    \/ \E a \in NamedLogins : MarkExhausted(a)
    \/ \E a \in NamedLogins : QuotaReset(a)
    \/ \E a \in NamedLogins : SetHold(a)
    \/ \E a \in NamedLogins : LiftHold(a)
    \/ \E t \in NamedLogins : BeginSwitch(t)
    \/ SignOut
    \/ AbortSwitchBeforeSignOut
    \/ CompleteSwitch
    \/ FailSwitchAfterSignOut
    \/ DaemonRestart

Fairness ==
    /\ \A s \in Sessions : WF_vars(ReleaseOrExpireLease(s))
    /\ WF_vars(\E t \in NamedLogins : BeginSwitch(t))
    /\ WF_vars(SignOut)
    /\ WF_vars(CompleteSwitch)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
(* Safety Invariants *)

TypeOK ==
    /\ slot_state \in [NamedLogins -> SlotStates]
    /\ readiness \in [NamedLogins -> ReadinessStates]
    /\ leases \in [Sessions -> AllLogins \cup {None}]
    /\ switch_from \in NamedLogins \cup {None}
    /\ switch_target \in NamedLogins \cup {None}
    /\ signed_out \in BOOLEAN
    /\ switch_guard \in BOOLEAN
    /\ restarts_left \in 0..MaxRestarts
    /\ failures_left \in 0..MaxFailures

\* Mutual exclusion: at most one named login is Active on the host slot.
AtMostOneActive ==
    Cardinality(ActiveLogins) <= 1

\* Switching excludes any Active owner on the host slot.
SwitchingExcludesActive ==
    AnySwitching => ActiveLogins = {}

\* Beside named logins on this host, the legacy unnamed alias never gets a lease.
NoLegacyAliasLease ==
    \A s \in Sessions : leases[s] # LegacyAlias

\* Every live lease belongs to the single Active named owner.
LeasesMatchActiveOwner ==
    \A s \in Sessions :
        leases[s] # None =>
            /\ leases[s] \in NamedLogins
            /\ slot_state[leases[s]] = "Active"

\* No active lease exists while the host slot is Switching.
NoLeasesDuringSwitch ==
    AnySwitching => ActiveLeaseCount = 0

-----------------------------------------------------------------------------
(* Action and Temporal Properties *)

\* Zero mid-turn kickout: signing out an account never happens with active leases.
NoMidTurnKickout ==
    [][ (~signed_out /\ signed_out') => ActiveLeaseCount = 0 ]_vars

\* Liveness and deadlock-free draining: when the active login stays exhausted
\* or signed out and a standby stays ready, draining leases and fair switch
\* steps eventually activate a ready standby.
DrainAndSwitchLiveness ==
    \A a, b \in NamedLogins :
        (a # b /\
         slot_state[a] = "Active" /\
         [](readiness[a] \in {"Exhausted", "SignedOut"} /\ readiness[b] = "Ready"))
        ~> (ActiveOwner # None /\
            (IF ActiveOwner = None THEN FALSE ELSE ActiveOwner # a /\ readiness[ActiveOwner] = "Ready"))

\* After a mid-switch restart or post-sign-out failure leaves no active owner,
\* a ready standby is eventually activated without deadlocking.
RecoverFromUnownedLiveness ==
    \A b \in NamedLogins :
        (ActiveOwner = None /\ ~switch_guard /\ [](readiness[b] = "Ready"))
        ~> (ActiveOwner # None /\
            (IF ActiveOwner = None THEN FALSE ELSE readiness[ActiveOwner] = "Ready"))

=============================================================================
