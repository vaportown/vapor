---------------------------- MODULE MissionFuel ----------------------------
(*
 * Design check for spec[ref mission.fuel.stop] and spec[ref mission.fuel.only-missions+2].
 * The runtime projects spend from complete priced turns and commits the
 * debit on settlement. The model abstracts that as an atomic receipt and
 * stop decision. It does not bound pricing or delivery time.
 *
 * One running session receives two metered turns. The first leaves one unit.
 * The second reaches the budget or crosses it. Only a crossing requires a
 * stop here. Equality makes no claim about whether an earlier stop is allowed.
 * One crash can interrupt stop delivery or its acknowledgement. The actor
 * eventually recovers and a continuously enabled delivery eventually runs.
 *)
EXTENDS Naturals
CONSTANT Flaw
Budget == 3
VARIABLES kind, lastCost, posted, charged, pending, stopped, acknowledged, life, replayed, continued
vars == <<kind, lastCost, posted, charged, pending, stopped, acknowledged, life, replayed, continued>>

Init ==
    /\ kind \in {"budgeted", "ephemeral"}
    /\ lastCost \in {1, 2}
    /\ posted = 0 /\ charged = 0
    /\ pending = FALSE /\ stopped = FALSE /\ acknowledged = FALSE
    /\ life = "first" /\ replayed = FALSE /\ continued = FALSE

\* The receipt number and any stop request commit with the debit.
Turn ==
    /\ life # "down" /\ posted < 2 /\ ~pending /\ ~stopped
    /\ posted' = posted + 1
    /\ charged' = charged + (IF posted = 0 THEN 2 ELSE lastCost)
    /\ pending' = (charged' > Budget /\ Flaw # "ignore_crossing"
                   /\ (kind = "budgeted" \/ Flaw = "outer_budget"))
    /\ UNCHANGED <<kind, lastCost, stopped, acknowledged, life, replayed, continued>>

Crash ==
    /\ life = "first" /\ posted = 2 /\ life' = "down"
    /\ UNCHANGED <<kind, lastCost, posted, charged, pending, stopped, acknowledged, replayed, continued>>
Restart ==
    /\ life = "down" /\ life' = "recovered"
    /\ UNCHANGED <<kind, lastCost, posted, charged, pending, stopped, acknowledged, replayed, continued>>
ReplayLast ==
    /\ life = "recovered" /\ ~replayed /\ replayed' = TRUE
    /\ charged' = IF Flaw = "double_charge" THEN charged + lastCost ELSE charged
    /\ UNCHANGED <<kind, lastCost, posted, pending, stopped, acknowledged, life, continued>>

\* The host stops the session separately from the actor recording that fact.
Stop ==
    /\ life # "down" /\ pending /\ ~stopped /\ stopped' = TRUE
    /\ UNCHANGED <<kind, lastCost, posted, charged, pending, acknowledged, life, replayed, continued>>
Acknowledge ==
    /\ life # "down" /\ pending /\ stopped /\ pending' = FALSE /\ acknowledged' = TRUE
    /\ UNCHANGED <<kind, lastCost, posted, charged, stopped, life, replayed, continued>>

\* The host can accept another automatic turn only before the stop is requested.
Continue ==
    /\ life # "down" /\ posted = 2 /\ ~pending /\ ~stopped /\ ~continued
    /\ continued' = TRUE
    /\ UNCHANGED <<kind, lastCost, posted, charged, pending, stopped, acknowledged, life, replayed>>

Next == Turn \/ Crash \/ Restart \/ ReplayLast \/ Stop \/ Acknowledge \/ Continue
Spec == Init /\ [][Next]_vars /\ WF_vars(Restart) /\ WF_vars(Stop) /\ WF_vars(Acknowledge)

\* Reconstruct the amount from distinct turns, independently of the debit.
Metered == CASE posted = 0 -> 0 [] posted = 1 -> 2 [] OTHER -> 2 + lastCost
Crossed == kind = "budgeted" /\ Metered > Budget
ChargedOnce == charged = Metered
CrossingFenced == Crossed => ~continued
EphemeralExempt == kind = "ephemeral" => ~pending /\ ~stopped
StopConfirmed == Crossed ~> (stopped /\ acknowledged)

\* Witness equality, recovery after a crossing, and work without a budget.
NeverEqual == ~(kind = "budgeted" /\ Metered = Budget)
NeverReconciled == ~(Crossed /\ replayed /\ stopped /\ acknowledged)
NoExemptContinuation == ~(kind = "ephemeral" /\ Metered > Budget /\ continued)
=============================================================================
