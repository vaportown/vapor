--------------------------- MODULE MissionOverlap ---------------------------
(*
 * Design check for spec[ref trigger.overlap.no-second-session+2]. The tests
 * exercise Mission event wakes and trigger starts separately, including a
 * lost launch reply. This model also includes the proposed link between
 * a Mission's trigger firings and those commands.
 *
 * Three distinct firings compete for one mission. Two is an example limit
 * for kept and group missions. Durable admission reserves a slot before the
 * host launch. A host observes starts independently of acknowledgements.
 * One crash loses volatile permissions. A reserved slot can remain unused,
 * so this checks exclusion and replay safety, without promising progress.
 *)
EXTENDS Naturals, FiniteSets
CONSTANT Flaw
Firings == 1..3
VARIABLES kind, stage, permits, running, starts, life, replay
vars == <<kind, stage, permits, running, starts, life, replay>>
ParallelLimit == 2
Slots == IF kind = "ordinary" THEN 1 ELSE ParallelLimit

Init ==
    /\ kind \in {"ordinary", "kept", "group"}
    /\ stage = [f \in Firings |-> "new"]
    /\ permits = {} /\ running = {} /\ starts = [f \in Firings |-> 0]
    /\ life = "first" /\ replay = 0

Fire(f) ==
    /\ life # "down" /\ stage[f] = "new"
    /\ stage' = [stage EXCEPT ![f] = "waiting"]
    /\ UNCHANGED <<kind, permits, running, starts, life, replay>>
Reserve(f) ==
    /\ life # "down" /\ stage[f] = "waiting"
    /\ Cardinality({g \in Firings : stage[g] = "confirmed"
                      \/ (stage[g] = "reserved" /\ Flaw # "ack_only")}) < Slots
    /\ stage' = [stage EXCEPT ![f] = "reserved"]
    /\ permits' = permits \cup {f}
    /\ UNCHANGED <<kind, running, starts, life, replay>>
Launch(f) ==
    /\ f \in permits
    /\ permits' = permits \ {f}
    /\ running' = running \cup {f}
    /\ starts' = [starts EXCEPT ![f] = @ + 1]
    /\ UNCHANGED <<kind, stage, life, replay>>
Acknowledge(f) ==
    /\ life # "down" /\ f \in running /\ stage[f] = "reserved"
    /\ stage' = [stage EXCEPT ![f] = "confirmed"]
    /\ UNCHANGED <<kind, permits, running, starts, life, replay>>
Finish(f) ==
    /\ life # "down" /\ stage[f] = "confirmed"
    /\ stage' = [stage EXCEPT ![f] = "finished"]
    /\ running' = running \ {f}
    /\ UNCHANGED <<kind, permits, starts, life, replay>>

Crash(f) ==
    /\ life = "first" /\ f \in running
    /\ life' = "down" /\ permits' = {}
    /\ replay' = f
    /\ UNCHANGED <<kind, stage, running, starts>>
Restart ==
    /\ life = "down" /\ life' = "recovered"
    /\ UNCHANGED <<kind, stage, permits, running, starts, replay>>
Replay(f) ==
    /\ life = "recovered" /\ replay = f /\ life' = "replayed"
    /\ stage' = IF Flaw = "forget_firing" /\ stage[f] = "finished"
                THEN [stage EXCEPT ![f] = "waiting"] ELSE stage
    /\ UNCHANGED <<kind, permits, running, starts, replay>>

Next == Restart \/
    \E f \in Firings : Fire(f) \/ Reserve(f) \/ Launch(f) \/ Acknowledge(f) \/ Finish(f) \/ Crash(f) \/ Replay(f)
Spec == Init /\ [][Next]_vars
WithinLimit ==
    /\ kind = "ordinary" => Cardinality(running) <= 1
    /\ kind \in {"kept", "group"} => Cardinality(running) <= ParallelLimit
OneLaunchPerFiring == \A f \in Firings : starts[f] <= 1

\* Reach capacity, with one more firing waiting and a duplicate after restart,
\* before any of the running sessions have acknowledged their launches.
FullBeforeAck ==
    /\ life = "replayed" /\ replay \in running /\ Cardinality(running) = Slots
    /\ \A f \in running : stage[f] = "reserved"
    /\ \E f \in Firings : stage[f] = "waiting"
NoOrdinaryRace == ~(kind = "ordinary" /\ FullBeforeAck)
NoKeptRace == ~(kind = "kept" /\ FullBeforeAck)
NoGroupRace == ~(kind = "group" /\ FullBeforeAck)
=============================================================================
