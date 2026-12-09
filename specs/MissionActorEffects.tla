-------------------------- MODULE MissionActorEffects --------------------------
(*
 * Effects on a subject while an earlier effect's outcome is unknown.
 *
 * Mission M has a session X. Its steps plan effects on X: `prompt` (not
 * repeat-safe), `continue` (a start that continues X, not repeat-safe), and
 * `stop` (repeat-safe). An effect's key is
 * `<claim>:<step>.<index>`, modelled as <<claim, step, index>> with the claim
 * fixed at 1. The executor starts an effect in one transaction that writes the
 * row `started` and the request to the target, and that first checks:
 * X is M's child; for `continue`, which starts something, M is active; and
 * no row on X that blocks the command is `unknown`: a row of the same
 * command, and for `continue` also a `prompt` row. Nothing blocks a stop,
 * and a mission that is paused or ending may plan and start one (the ending
 * step stops every child). A refused effect is `failed` and nothing reaches
 * the target. The same check runs when a step plans the effect.
 *
 * A target claims a request and carries it out; the outcome reaches the daemon
 * or is lost (a crash, a timeout), and a lost outcome makes the row `unknown`
 * with an outcome Decision. A later exact observation resolves it. A rule may
 * answer `it_happened` or `leave_unknown` for any command, and `it_did_not` or
 * `retry` only for a repeat-safe one; the person may choose any of them, and
 * `retry` plans the same command again under a new key. `leave_unknown` closes
 * the Decision and leaves the row `unknown`, so the refusal stays.
 *
 * The person may pause, resume, or end M, and may move X to another mission.
 *
 * `Flaw` selects a liar configuration:
 *   "none"             the design as modelled
 *   "no_refusal"       a new effect is not refused while a row is unknown
 *   "leave_lifts"      the refusal looks at open Decisions, not at unknown
 *                      rows, so `leave_unknown` lifts it
 *   "same_command"     only a row of the same command blocks, so an unknown
 *                      `prompt` does not block `continue`
 *   "rule_did_not"     a rule may answer `it_did_not` for a prompt
 *   "no_parent_check"  the executor does not check that X is M's child
 *   "no_active_check"  the executor does not check that M is active
 *   "split_start"      the row is written `started` before, and apart from,
 *                      the request
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxSteps,   \* Bound on steps that plan an effect
    Flaw

Claim == 1
Cmds == {"prompt", "continue", "stop"}
RepeatSafe == {"stop"}
Keys == {<<Claim, n, 0>> : n \in 1..MaxSteps}
Statuses == {"none", "planned", "started", "ok", "failed", "unknown"}

VARIABLES
    status,    \* [Keys -> Statuses]
    cmd,       \* [Keys -> Cmds \cup {"none"}]
    by,        \* [Keys -> who wrote the result]
    asked,     \* keys with an open outcome Decision
    req,       \* the world: [Keys -> {"none", "queued", "claimed", "ok", "failed"}]
    lostOut,   \* keys whose outcome will not reach the daemon
    steps,     \* steps taken
    mstatus,   \* "active", "paused", "ending"
    parentX,   \* "M" or "other"
    bad        \* ghost: broken rules, as <<kind, key>>

vars == <<status, cmd, by, asked, req, lostOut, steps, mstatus, parentX, bad>>

Init ==
    /\ status = [k \in Keys |-> "none"]
    /\ cmd = [k \in Keys |-> "none"]
    /\ by = [k \in Keys |-> ""]
    /\ asked = {}
    /\ req = [k \in Keys |-> "none"]
    /\ lostOut = {}
    /\ steps = 0
    /\ mstatus = "active"
    /\ parentX = "M"
    /\ bad = {}

\* The commands whose unknown row on X blocks command c.
BlockedBy(c) == CASE c = "continue" -> {"continue", "prompt"}
                  [] c = "prompt"   -> {"prompt"}
                  [] c = "stop"     -> {}
KernelBlockedBy(c) == IF Flaw = "same_command" THEN {c} ELSE BlockedBy(c)

\* A new effect is refused while a blocking row on X is unknown.
Blocked(k, c) ==
    IF Flaw = "no_refusal" THEN FALSE
    ELSE IF Flaw = "leave_lifts" THEN \E j \in asked : j # k /\ cmd[j] \in KernelBlockedBy(c)
    ELSE \E j \in Keys : j # k /\ cmd[j] \in KernelBlockedBy(c) /\ status[j] = "unknown"
ReallyBlocked(k, c) ==
    \E j \in Keys : j # k /\ cmd[j] \in BlockedBy(c) /\ status[j] = "unknown"

NextKey == <<Claim, steps + 1, 0>>

\* A step of M plans an effect on X (also used for the person's retry).
PlanEffect(c) ==
    /\ steps < MaxSteps /\ (mstatus = "active" \/ c = "stop") /\ parentX = "M"
    /\ LET k == NextKey IN
       /\ cmd' = [cmd EXCEPT ![k] = c]
       /\ status' = [status EXCEPT ![k] = IF Blocked(k, c) THEN "failed" ELSE "planned"]
       /\ by' = [by EXCEPT ![k] = IF Blocked(k, c) THEN "refused" ELSE ""]
    /\ steps' = steps + 1
    /\ UNCHANGED <<asked, req, lostOut, mstatus, parentX, bad>>

ParentOK == Flaw = "no_parent_check" \/ parentX = "M"
\* Only a command that starts something needs an active mission.
StartsSomething(c) == c = "continue"
ActiveOK(c) == Flaw = "no_active_check" \/ ~StartsSomething(c) \/ mstatus = "active"

\* The executor's start transaction: the checks, the row, and the request.
Start(k) ==
    /\ status[k] = "planned"
    /\ IF ParentOK /\ ActiveOK(cmd[k]) /\ ~Blocked(k, cmd[k])
       THEN /\ status' = [status EXCEPT ![k] = "started"]
            /\ req' = IF Flaw = "split_start" THEN req ELSE [req EXCEPT ![k] = "queued"]
            /\ bad' = bad \cup
                      (IF ReallyBlocked(k, cmd[k]) THEN {<<"unknown_pending", k>>} ELSE {})
                      \cup (IF parentX # "M" \/ (StartsSomething(cmd[k]) /\ mstatus # "active")
                            THEN {<<"recheck", k>>} ELSE {})
            /\ UNCHANGED by
       ELSE /\ status' = [status EXCEPT ![k] = "failed"]
            /\ by' = [by EXCEPT ![k] = "refused"]
            /\ UNCHANGED <<req, bad>>
    /\ UNCHANGED <<cmd, asked, lostOut, steps, mstatus, parentX>>

\* The second write of a split start (liar only).
Enqueue(k) ==
    /\ Flaw = "split_start"
    /\ status[k] = "started" /\ req[k] = "none"
    /\ req' = [req EXCEPT ![k] = "queued"]
    /\ UNCHANGED <<status, cmd, by, asked, lostOut, steps, mstatus, parentX, bad>>

TargetClaims(k) ==
    /\ req[k] = "queued"
    /\ req' = [req EXCEPT ![k] = "claimed"]
    /\ UNCHANGED <<status, cmd, by, asked, lostOut, steps, mstatus, parentX, bad>>

\* The target finishes; the outcome may be lost on its way back.
TargetDone(k, out) ==
    /\ req[k] = "claimed"
    /\ req' = [req EXCEPT ![k] = out]
    /\ IF k \in lostOut
       THEN UNCHANGED <<status, by>>
       ELSE /\ status[k] = "started"
            /\ status' = [status EXCEPT ![k] = out]
            /\ by' = [by EXCEPT ![k] = "exec"]
    /\ UNCHANGED <<cmd, asked, lostOut, steps, mstatus, parentX, bad>>

\* The daemon cannot tell what happened to a claimed request: `unknown`.
Uncertain(k) ==
    /\ status[k] = "started" /\ req[k] = "claimed"
    /\ status' = [status EXCEPT ![k] = "unknown"]
    /\ by' = [by EXCEPT ![k] = "observe"]
    /\ asked' = asked \cup {k}
    /\ lostOut' = lostOut \cup {k}
    /\ UNCHANGED <<cmd, req, steps, mstatus, parentX, bad>>

\* A later exact observation resolves an unknown row.
LateObserve(k) ==
    /\ status[k] = "unknown" /\ req[k] \in {"ok", "failed"}
    /\ status' = [status EXCEPT ![k] = req[k]]
    /\ by' = [by EXCEPT ![k] = "observe"]
    /\ asked' = asked \ {k}
    /\ UNCHANGED <<cmd, req, lostOut, steps, mstatus, parentX, bad>>

\* An answer to the outcome Decision.
Answer(k, stage, choice) ==
    /\ k \in asked /\ status[k] = "unknown"
    /\ choice \in {"it_did_not", "retry"} /\ stage = "rule" =>
         (cmd[k] \in RepeatSafe \/ Flaw = "rule_did_not")
    /\ asked' = asked \ {k}
    /\ CASE choice = "it_happened" ->
              /\ status' = [status EXCEPT ![k] = "ok"]
              /\ by' = [by EXCEPT ![k] = stage]
              /\ UNCHANGED <<cmd, steps, bad>>
         [] choice = "leave_unknown" ->
              UNCHANGED <<status, by, cmd, steps, bad>>
         [] choice = "it_did_not" ->
              /\ status' = [status EXCEPT ![k] = "failed"]
              /\ by' = [by EXCEPT ![k] = stage]
              /\ bad' = IF stage # "person" /\ cmd[k] \notin RepeatSafe
                        THEN bad \cup {<<"did_not", k>>} ELSE bad
              /\ UNCHANGED <<cmd, steps>>
         [] choice = "retry" ->
              /\ steps < MaxSteps
              /\ LET n == NextKey IN
                 /\ status' = [status EXCEPT ![k] = "failed", ![n] = "planned"]
                 /\ by' = [by EXCEPT ![k] = stage]
                 /\ cmd' = [cmd EXCEPT ![n] = cmd[k]]
              /\ steps' = steps + 1
              /\ bad' = IF stage # "person" /\ cmd[k] \notin RepeatSafe
                        THEN bad \cup {<<"did_not", k>>} ELSE bad
    /\ UNCHANGED <<req, lostOut, mstatus, parentX>>

\* The person pauses, resumes, or ends M, or moves X away.
Person(act) ==
    /\ CASE act = "pause"  -> mstatus = "active" /\ mstatus' = "paused" /\ UNCHANGED parentX
         [] act = "resume" -> mstatus = "paused" /\ mstatus' = "active" /\ UNCHANGED parentX
         [] act = "end"    -> mstatus # "ending" /\ mstatus' = "ending" /\ UNCHANGED parentX
         [] act = "move"   -> parentX = "M" /\ parentX' = "other" /\ UNCHANGED mstatus
    /\ UNCHANGED <<status, cmd, by, asked, req, lostOut, steps, bad>>

Next ==
    \/ \E c \in Cmds : PlanEffect(c)
    \/ \E k \in Keys : Start(k) \/ Enqueue(k) \/ TargetClaims(k) \/ Uncertain(k)
                       \/ LateObserve(k)
    \/ \E k \in Keys, out \in {"ok", "failed"} : TargetDone(k, out)
    \/ \E k \in Keys, s \in {"rule", "person"},
          c \in {"it_happened", "it_did_not", "retry", "leave_unknown"} : Answer(k, s, c)
    \/ \E a \in {"pause", "resume", "end", "move"} : Person(a)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ status \in [Keys -> Statuses]
    /\ mstatus \in {"active", "paused", "ending"}

\* No effect starts while a row on the same subject that blocks it is unknown,
\* whether or not its Decision is open. Nothing blocks a stop.
UnknownPendingRefused ==
    \A k \in Keys : <<"unknown_pending", k>> \notin bad

\* For a command that is not repeat-safe, only the person says an unknown
\* effect did not happen (or retries it).
DidNotByPerson ==
    \A k \in Keys : <<"did_not", k>> \notin bad

\* An effect starts only while its subject is the mission's child, and an
\* effect that starts something only while the mission is active.
StartRechecked ==
    \A k \in Keys : <<"recheck", k>> \notin bad

\* A started row always has its request written with it.
RequestWithStart ==
    \A k \in Keys : status[k] = "started" => req[k] # "none"
=============================================================================
