--------------------------- MODULE SessionApproval ---------------------------
(*
 * Copyright 2026 XTE Industries LLC
 * SPDX-License-Identifier: FSL-1.1-MIT
 *
 * Formal TLA+ specification of Vapor's session approval authority and wrapper
 * identity protocol across `vapord`, `vapor-store`, and the local `vapor`
 * PTY wrapper.
 *
 * Models:
 *   - Durable per-session policy `(desired_rev, desired_enabled)` in SQLite
 *     versus in-memory wrapper enrollment and PTY acknowledgment state.
 *   - Wrapper identity `(session, pid, birth, instance, limits)` with OS PID
 *     exit/recycling, release-upgrade moves, and staleness (`FRESH`).
 *   - Claude `begin_hook` wait window before first enrollment, asynchronous
 *     judge review, and commit-time revalidation (`hook_is_current`).
 *   - Daemon restart (clearing in-memory enrollment while preserving durable
 *     policy and explicit PTY Off), session rotation (`attach_task`), and
 *     Rex pane recovery (clearing approvals until explicit re-enablement).
 *
 * Negative-control flaws selected via `Flaw`:
 *   - "none"         : full fail-closed protocol (must satisfy all properties).
 *   - "stale_rev"    : commit checks `desired_enabled` without matching
 *                      `desired_rev = hook_snap.rev`, letting Off->On revive
 *                      an in-flight verdict.
 *   - "rex_leak"     : Rex recovery forgets to clear approvals on the
 *                      recovered pane.
 *   - "recycled_pid" : commit checks only PID liveness without verifying
 *                      process birth, letting a recycled PID inherit a hook.
 *   - "evict_stale"  : stale enrollment is evicted from daemon memory while
 *                      the task is still live, letting a hook mistake a
 *                      restricted or stale enrollment for an unregistered
 *                      launch.
 *)

EXTENDS Integers

CONSTANTS
    Flaw,           \* "none", "stale_rev", "rex_leak", "recycled_pid", "evict_stale"
    MaxRev,         \* Upper bound on policy revision (e.g., 3)
    MaxBirth,       \* Upper bound on OS process birth counter (e.g., 2)
    MaxFaults       \* Upper bound on daemon restarts plus staleness faults (e.g., 2)

Sessions == {"s1", "s2"}
Instances == {"i1", "i2"}
Pids == {1, 2}
Limits == {"auto", "review"}
HookStates == {"idle", "waiting", "judging"}

NoPresence == [
    present     |-> FALSE,
    session     |-> "none",
    pid         |-> 0,
    birth       |-> 0,
    instance    |-> "none",
    limits      |-> "auto",
    offered_rev |-> 0,
    ack_rev     |-> 0,
    stale       |-> FALSE
]

NoSnap == [
    session  |-> "none",
    pid      |-> 0,
    birth    |-> 0,
    rev      |-> 0,
    instance |-> "none"
]

VARIABLES
    desired_rev,       \* Durable SQLite revision (1..MaxRev)
    desired_enabled,   \* Durable SQLite enabled bit (BOOLEAN)
    task_session,      \* Active wrapper session ID bound to the task
    task_pid,          \* PID recorded on the task
    os_birth,          \* [Pids -> 0..MaxBirth], 0 means exited/no process
    rex_recovered,     \* TRUE after Rex recovery until explicit PersonChange(TRUE)
    wrapper_instance,  \* Current live wrapper's instance ID
    wrapper_limits,    \* Current live wrapper's permission mode ("auto" | "review")
    enrolled,          \* Daemon in-memory Presence record (NoPresence when absent)
    daemon_seen_limits,\* Limits observed for task_session in this daemon lifetime
    pty_known,         \* Wrapper PTY gate knows the daemon's current setting
    pty_enabled,       \* Wrapper PTY gate allows automatic PTY writes
    pty_rev,           \* Policy revision applied at the wrapper PTY gate
    hook_state,        \* "idle", "waiting" (Claude 3s window), or "judging"
    hook_snap,         \* HookPolicy snapshot captured when the hook began
    faults_left,       \* Remaining transient daemon-restart / staleness faults
    exec_toggle,       \* Flips on every executed approval (action-property witness)
    bad_rev,           \* Violation flag: approval executed on stale/disabled revision
    bad_identity,      \* Violation flag: approval executed on wrong session/PID/birth/instance
    bad_rex,           \* Violation flag: approval executed after Rex recovery without re-enable
    bad_limits         \* Violation flag: approval executed on restricted or stale enrollment

vars == <<
    desired_rev, desired_enabled, task_session, task_pid, os_birth,
    rex_recovered, wrapper_instance, wrapper_limits, enrolled,
    daemon_seen_limits, pty_known, pty_enabled, pty_rev,
    hook_state, hook_snap, faults_left, exec_toggle,
    bad_rev, bad_identity, bad_rex, bad_limits
>>

TypeOK ==
    /\ desired_rev \in 1..MaxRev
    /\ desired_enabled \in BOOLEAN
    /\ task_session \in Sessions
    /\ task_pid \in Pids
    /\ os_birth \in [Pids -> 0..MaxBirth]
    /\ rex_recovered \in BOOLEAN
    /\ wrapper_instance \in Instances
    /\ wrapper_limits \in Limits
    /\ enrolled.present \in BOOLEAN
    /\ enrolled.session \in Sessions \cup {"none"}
    /\ enrolled.pid \in Pids \cup {0}
    /\ enrolled.birth \in 0..MaxBirth
    /\ enrolled.instance \in Instances \cup {"none"}
    /\ enrolled.limits \in Limits
    /\ enrolled.offered_rev \in 0..MaxRev
    /\ enrolled.ack_rev \in 0..MaxRev
    /\ enrolled.stale \in BOOLEAN
    /\ daemon_seen_limits \in Limits \cup {"none"}
    /\ pty_known \in BOOLEAN
    /\ pty_enabled \in BOOLEAN
    /\ pty_rev \in 0..MaxRev
    /\ hook_state \in HookStates
    /\ hook_snap.session \in Sessions \cup {"none"}
    /\ hook_snap.pid \in Pids \cup {0}
    /\ hook_snap.birth \in 0..MaxBirth
    /\ hook_snap.rev \in 0..MaxRev
    /\ hook_snap.instance \in Instances \cup {"none"}
    /\ faults_left \in 0..MaxFaults
    /\ exec_toggle \in BOOLEAN
    /\ bad_rev \in BOOLEAN
    /\ bad_identity \in BOOLEAN
    /\ bad_rex \in BOOLEAN
    /\ bad_limits \in BOOLEAN

Init ==
    /\ desired_rev = 1
    /\ desired_enabled = TRUE
    /\ task_session = "s1"
    /\ task_pid = 1
    /\ os_birth = [p \in Pids |-> 1]
    /\ rex_recovered = FALSE
    /\ wrapper_instance = "i1"
    /\ wrapper_limits \in Limits
    /\ enrolled = NoPresence
    /\ daemon_seen_limits = "none"
    /\ pty_known = FALSE
    /\ pty_enabled = FALSE
    /\ pty_rev = 0
    /\ hook_state = "idle"
    /\ hook_snap = NoSnap
    /\ faults_left = MaxFaults
    /\ exec_toggle = FALSE
    /\ bad_rev = FALSE
    /\ bad_identity = FALSE
    /\ bad_rex = FALSE
    /\ bad_limits = FALSE

-----------------------------------------------------------------------------
(* Helpers matching `session_approval.rs` and `approvals.rs` *)

LivePresenceMatchesTask ==
    /\ enrolled.present
    /\ ~enrolled.stale
    /\ enrolled.session = task_session
    /\ enrolled.pid = task_pid
    /\ os_birth[task_pid] # 0
    /\ enrolled.birth = os_birth[task_pid]

\* Mirrors `Sessions::hook_policy` when `enabled` is checked.
HookPolicyAllows ==
    /\ desired_enabled
    /\ os_birth[task_pid] # 0
    /\ enrolled.present =>
        /\ enrolled.session = task_session
        /\ enrolled.pid = task_pid
        /\ enrolled.birth = os_birth[task_pid]
        /\ ~enrolled.stale
        /\ enrolled.limits = "auto"

-----------------------------------------------------------------------------
(* Wrapper synchronization and PTY acknowledgment *)

\* First sync (enrollment) or refresh after a revision change or staleness.
\* Sets `offered_rev = desired_rev` and updates the wrapper's local PTY gate,
\* while `ack_rev` remains unconfirmed until `WrapperAckSync`.
WrapperOfferSync ==
    /\ os_birth[task_pid] # 0
    /\ \/ ~enrolled.present
       \/ /\ enrolled.present
          /\ enrolled.session = task_session
          /\ enrolled.pid = task_pid
          /\ enrolled.birth = os_birth[task_pid]
          /\ enrolled.instance = wrapper_instance
          /\ enrolled.limits = wrapper_limits
    /\ \/ ~enrolled.present
       \/ enrolled.stale
       \/ enrolled.offered_rev # desired_rev
       \/ ~pty_known
       \/ pty_enabled # desired_enabled
       \/ pty_rev # desired_rev
    /\ enrolled' = [
           present     |-> TRUE,
           session     |-> task_session,
           pid         |-> task_pid,
           birth       |-> os_birth[task_pid],
           instance    |-> wrapper_instance,
           limits      |-> wrapper_limits,
           offered_rev |-> desired_rev,
           ack_rev     |-> IF enrolled.present /\ enrolled.ack_rev = desired_rev
                           THEN desired_rev
                           ELSE 0,
           stale       |-> FALSE
       ]
    /\ daemon_seen_limits' = wrapper_limits
    /\ pty_known' = TRUE
    /\ pty_enabled' = desired_enabled
    /\ pty_rev' = desired_rev
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits,
           hook_state, hook_snap, faults_left, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Follow-up sync after the wrapper has committed `desired_rev` at its PTY gate.
WrapperAckSync ==
    /\ LivePresenceMatchesTask
    /\ enrolled.instance = wrapper_instance
    /\ enrolled.offered_rev = desired_rev
    /\ enrolled.ack_rev # desired_rev
    /\ pty_known
    /\ pty_rev = desired_rev
    /\ enrolled' = [enrolled EXCEPT !.ack_rev = desired_rev]
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits, daemon_seen_limits,
           pty_known, pty_enabled, pty_rev,
           hook_state, hook_snap, faults_left, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Wrapper heartbeat ages past FRESH (30s). The valid daemon retains the stale
\* Presence while the task remains bound; the `evict_stale` mutant deletes it.
WrapperGoStale ==
    /\ faults_left > 0
    /\ enrolled.present
    /\ ~enrolled.stale
    /\ faults_left' = faults_left - 1
    /\ enrolled' = IF Flaw = "evict_stale"
                   THEN NoPresence
                   ELSE [enrolled EXCEPT !.stale = TRUE]
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits, daemon_seen_limits,
           pty_known, pty_enabled, pty_rev,
           hook_state, hook_snap, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Same live OS process moves to a new Vapor release with a fresh instance ID.
WrapperMoveRelease ==
    /\ os_birth[task_pid] # 0
    /\ wrapper_instance = "i1"
    /\ wrapper_instance' = "i2"
    /\ wrapper_limits' \in Limits
    /\ enrolled' = NoPresence
    /\ daemon_seen_limits' = "none"
    /\ pty_known' = FALSE
    /\ pty_enabled' = FALSE
    /\ pty_rev' = 0
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, hook_state, hook_snap, faults_left, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

-----------------------------------------------------------------------------
(* Person policy control, restarts, PID recycling, rotation, and Rex recovery *)

\* Person toggles approval on or off through `/v2/session-approval/set`.
\* Requires a live matching enrollment; advances revision and leaves `ack_rev`
\* unapplied until the wrapper syncs. Explicit re-enable clears `rex_recovered`.
PersonChange(target) ==
    /\ LivePresenceMatchesTask
    /\ target # desired_enabled
    /\ desired_rev < MaxRev
    /\ desired_rev' = desired_rev + 1
    /\ desired_enabled' = target
    /\ rex_recovered' = IF target THEN FALSE ELSE rex_recovered
    /\ UNCHANGED <<
           task_session, task_pid, os_birth, wrapper_instance, wrapper_limits,
           enrolled, daemon_seen_limits, pty_known, pty_enabled, pty_rev,
           hook_state, hook_snap, faults_left, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Daemon restarts: in-memory enrollment and in-flight HTTP hooks vanish, while
\* durable SQLite `(desired_rev, desired_enabled)` survives. A disconnected
\* wrapper forgets an enabled state (fail closed) but retains an explicit Off.
DaemonRestart ==
    /\ faults_left > 0
    /\ enrolled.present \/ pty_known \/ hook_state # "idle"
    /\ faults_left' = faults_left - 1
    /\ enrolled' = NoPresence
    /\ daemon_seen_limits' = "none"
    /\ pty_known' = IF pty_known /\ ~pty_enabled THEN TRUE ELSE FALSE
    /\ pty_enabled' = FALSE
    /\ pty_rev' = IF pty_known /\ ~pty_enabled THEN pty_rev ELSE 0
    /\ hook_state' = "idle"
    /\ hook_snap' = NoSnap
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Original wrapper process exits and the OS recycles its PID with a new birth
\* before the daemon task reaper updates `task_pid`.
ProcessRecycle ==
    /\ os_birth[task_pid] = 1
    /\ os_birth' = [os_birth EXCEPT ![task_pid] = 2]
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid,
           rex_recovered, wrapper_instance, wrapper_limits,
           enrolled, daemon_seen_limits, pty_known, pty_enabled, pty_rev,
           hook_state, hook_snap, faults_left, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Wrapper process exits without PID reuse.
ProcessExit ==
    /\ os_birth[task_pid] # 0
    /\ os_birth' = [os_birth EXCEPT ![task_pid] = 0]
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid,
           rex_recovered, wrapper_instance, wrapper_limits,
           enrolled, daemon_seen_limits, pty_known, pty_enabled, pty_rev,
           hook_state, hook_snap, faults_left, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Task rotates/reattaches to a new wrapper session ID (`attach_task`),
\* preserving durable policy while invalidating the previous session binding.
RotateSession ==
    /\ task_session = "s1"
    /\ task_session' = "s2"
    /\ wrapper_instance' = "i1"
    /\ wrapper_limits' \in Limits
    /\ enrolled' = NoPresence
    /\ daemon_seen_limits' = "none"
    /\ pty_known' = FALSE
    /\ pty_enabled' = FALSE
    /\ pty_rev' = 0
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_pid, os_birth, rex_recovered,
           hook_state, hook_snap, faults_left, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Rex recovers a lost pane under a new wrapper session and process.
\* Must clear approvals (`desired_enabled' = FALSE`) until explicit
\* re-enablement by the person. The `rex_leak` mutant omits clearing approvals.
RexRecover ==
    /\ task_session = "s1"
    /\ ~rex_recovered
    /\ Flaw = "rex_leak" \/ ~desired_enabled \/ desired_rev < MaxRev
    /\ task_session' = "s2"
    /\ task_pid' = 2
    /\ os_birth' = [os_birth EXCEPT ![2] = 1]
    /\ rex_recovered' = TRUE
    /\ wrapper_instance' = "i1"
    /\ wrapper_limits' \in Limits
    /\ enrolled' = NoPresence
    /\ daemon_seen_limits' = "none"
    /\ pty_known' = FALSE
    /\ pty_enabled' = FALSE
    /\ pty_rev' = 0
    /\ IF Flaw = "rex_leak"
       THEN UNCHANGED <<desired_rev, desired_enabled>>
       ELSE IF desired_enabled
            THEN /\ desired_rev' = desired_rev + 1
                 /\ desired_enabled' = FALSE
            ELSE UNCHANGED <<desired_rev, desired_enabled>>
    /\ UNCHANGED <<
           hook_state, hook_snap, faults_left, exec_toggle,
           bad_rev, bad_identity, bad_rex, bad_limits
       >>

-----------------------------------------------------------------------------
(* Claude begin_hook 3s wait window and asynchronous judge verdict arrival *)

\* A native hook request arrives. When the wrapper is already enrolled, the
\* hook enters judging directly; otherwise Claude waits up to 3s for first
\* wrapper enrollment before spending a judge call.
HookBegin ==
    /\ hook_state = "idle"
    /\ HookPolicyAllows
    /\ IF enrolled.present
       THEN /\ hook_state' = "judging"
            /\ hook_snap' = [
                   session  |-> task_session,
                   pid      |-> task_pid,
                   birth    |-> os_birth[task_pid],
                   rev      |-> desired_rev,
                   instance |-> enrolled.instance
               ]
       ELSE /\ hook_state' = "waiting"
            /\ hook_snap' = [
                   session  |-> task_session,
                   pid      |-> task_pid,
                   birth    |-> os_birth[task_pid],
                   rev      |-> desired_rev,
                   instance |-> "none"
               ]
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits,
           enrolled, daemon_seen_limits, pty_known, pty_enabled, pty_rev,
           faults_left, exec_toggle, bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Wrapper enrolls while Claude's `begin_hook` is in its 3s wait window.
\* Re-validates revision, birth, session, and limits; fails closed on mismatch.
HookWakeEnroll ==
    /\ hook_state = "waiting"
    /\ enrolled.present
    /\ IF /\ HookPolicyAllows
          /\ task_session = hook_snap.session
          /\ task_pid = hook_snap.pid
          /\ os_birth[task_pid] = hook_snap.birth
          /\ desired_rev = hook_snap.rev
       THEN /\ hook_state' = "judging"
            /\ hook_snap' = [hook_snap EXCEPT !.instance = enrolled.instance]
       ELSE /\ hook_state' = "idle"
            /\ hook_snap' = NoSnap
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits,
           enrolled, daemon_seen_limits, pty_known, pty_enabled, pty_rev,
           faults_left, exec_toggle, bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* The 3s wait window expires. Re-validates `hook_policy` before judging.
HookWaitExpire ==
    /\ hook_state = "waiting"
    /\ IF /\ HookPolicyAllows
          /\ task_session = hook_snap.session
          /\ task_pid = hook_snap.pid
          /\ os_birth[task_pid] = hook_snap.birth
          /\ desired_rev = hook_snap.rev
       THEN /\ hook_state' = "judging"
            /\ hook_snap' = IF enrolled.present
                            THEN [hook_snap EXCEPT !.instance = enrolled.instance]
                            ELSE hook_snap
       ELSE /\ hook_state' = "idle"
            /\ hook_snap' = NoSnap
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits,
           enrolled, daemon_seen_limits, pty_known, pty_enabled, pty_rev,
           faults_left, exec_toggle, bad_rev, bad_identity, bad_rex, bad_limits
       >>

\* Judge returns Approve. `hook_is_current` must re-check durable policy,
\* exact revision, session binding, PID, process birth, and wrapper enrollment.
JudgeApproveCommit ==
    /\ hook_state = "judging"
    /\ LET rev_ok ==
               desired_enabled
               /\ (Flaw = "stale_rev" \/ desired_rev = hook_snap.rev)
           birth_ok ==
               os_birth[task_pid] # 0
               /\ (Flaw = "recycled_pid" \/ os_birth[task_pid] = hook_snap.birth)
           session_ok ==
               task_session = hook_snap.session /\ task_pid = hook_snap.pid
           enroll_ok ==
               IF enrolled.present
               THEN /\ enrolled.session = task_session
                    /\ enrolled.pid = task_pid
                    /\ (Flaw = "recycled_pid" \/ enrolled.birth = os_birth[task_pid])
                    /\ enrolled.instance = hook_snap.instance
                    /\ enrolled.limits = "auto"
                    /\ ~enrolled.stale
               ELSE hook_snap.instance = "none"
           commits == rev_ok /\ birth_ok /\ session_ok /\ enroll_ok
       IN /\ hook_state' = "idle"
          /\ hook_snap' = NoSnap
          /\ IF commits
             THEN /\ exec_toggle' = ~exec_toggle
                  /\ bad_rev' = (bad_rev \/ ~(desired_enabled /\ desired_rev = hook_snap.rev))
                  /\ bad_identity' = (bad_identity \/ ~(
                         task_session = hook_snap.session
                         /\ task_pid = hook_snap.pid
                         /\ os_birth[task_pid] # 0
                         /\ os_birth[task_pid] = hook_snap.birth
                         /\ (enrolled.present =>
                                /\ enrolled.session = hook_snap.session
                                /\ enrolled.pid = hook_snap.pid
                                /\ enrolled.birth = os_birth[task_pid]
                                /\ enrolled.instance = hook_snap.instance)
                     ))
                  /\ bad_rex' = (bad_rex \/ rex_recovered)
                  /\ bad_limits' = (bad_limits \/ (
                         daemon_seen_limits = "review"
                         \/ (enrolled.present /\ (enrolled.limits # "auto" \/ enrolled.stale))
                     ))
             ELSE UNCHANGED <<exec_toggle, bad_rev, bad_identity, bad_rex, bad_limits>>
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits,
           enrolled, daemon_seen_limits, pty_known, pty_enabled, pty_rev,
           faults_left
       >>

\* Judge escalates to the person or cancels.
JudgeEscalateOrCancel ==
    /\ hook_state = "judging"
    /\ hook_state' = "idle"
    /\ hook_snap' = NoSnap
    /\ UNCHANGED <<
           desired_rev, desired_enabled, task_session, task_pid, os_birth,
           rex_recovered, wrapper_instance, wrapper_limits,
           enrolled, daemon_seen_limits, pty_known, pty_enabled, pty_rev,
           faults_left, exec_toggle, bad_rev, bad_identity, bad_rex, bad_limits
       >>

-----------------------------------------------------------------------------
(* Specifications *)

Next ==
    \/ WrapperOfferSync
    \/ WrapperAckSync
    \/ WrapperGoStale
    \/ WrapperMoveRelease
    \/ PersonChange(FALSE)
    \/ PersonChange(TRUE)
    \/ DaemonRestart
    \/ ProcessRecycle
    \/ ProcessExit
    \/ RotateSession
    \/ RexRecover
    \/ HookBegin
    \/ HookWakeEnroll
    \/ HookWaitExpire
    \/ JudgeApproveCommit
    \/ JudgeEscalateOrCancel

Spec == Init /\ [][Next]_vars

\* Progress specification: weak fairness on wrapper synchronization and the
\* bounded Claude hook wait window.
SpecProgress ==
    /\ Spec
    /\ WF_vars(WrapperOfferSync)
    /\ WF_vars(WrapperAckSync)
    /\ WF_vars(HookWakeEnroll)
    /\ WF_vars(HookWaitExpire)

-----------------------------------------------------------------------------
(* Safety invariants and action properties *)

NoStaleRevision == ~bad_rev
NoIdentityOrBirthMismatch == ~bad_identity
NoRexRecoveryLeak == ~bad_rex
NoRestrictedOrStaleExecution == ~bad_limits

\* Disabling approvals overrides any in-flight hook or verdict immediately.
DisableOverridesInFlight ==
    [][~desired_enabled => exec_toggle' = exec_toggle]_vars

\* The daemon never records an acknowledgment ahead of what it offered or of
\* the durable policy revision, and an acknowledged revision matches the PTY.
AckConsistentWithPolicy ==
    enrolled.present =>
        /\ enrolled.ack_rev <= enrolled.offered_rev
        /\ enrolled.offered_rev <= desired_rev
        /\ (enrolled.ack_rev = desired_rev /\ ~enrolled.stale
            => pty_known /\ pty_rev = desired_rev /\ pty_enabled = desired_enabled)

\* A disconnected wrapper never enables automatic PTY writes.
PtyFailClosedOnDisconnect == ~pty_known => ~pty_enabled

-----------------------------------------------------------------------------
(* Liveness properties (checked under SpecProgress) *)

\* A Claude hook waiting in the 3s enrollment window always eventually leaves
\* the wait state (never stalls indefinitely).
HookWaitCompletes ==
    [](hook_state = "waiting" => <>(hook_state # "waiting"))

\* Once approvals stay disabled and the live wrapper process remains matched
\* (no further restarts, exits, or PID reuse), the wrapper eventually syncs,
\* disables its PTY gate, and acknowledges the disabled revision.
DisableReachesPty ==
    (<>[] (/\ ~desired_enabled
           /\ os_birth[task_pid] # 0
           /\ (enrolled.present =>
                  /\ enrolled.session = task_session
                  /\ enrolled.pid = task_pid
                  /\ enrolled.birth = os_birth[task_pid]
                  /\ enrolled.instance = wrapper_instance
                  /\ enrolled.limits = wrapper_limits)))
    => <>[] (/\ ~pty_enabled
             /\ enrolled.present
             /\ enrolled.ack_rev = desired_rev)

=============================================================================
