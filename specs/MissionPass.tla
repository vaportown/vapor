--------------------------- MODULE MissionPass ----------------------------
EXTENDS Integers, FiniteSets

\* Each durable ID represents one bounded pass of one installation's Mission.
\* A permit belongs to the controller whose SQLite claim transaction succeeded.
\* A crash can lose a permit or a Rex acknowledgement. Neither is reissued.
CONSTANTS Runs, Actors, Capacity, Reserve, Flaw
None == "none"
VARIABLES mode, wake, active, phase, permit, up, starts, billed, cash
vars == <<mode,wake,active,phase,permit,up,starts,billed,cash>>
Open == {"reserved","claimed","finished"}
Phases == Open \cup {"unused","cancelled","estimated","measured"}

Init ==
    /\ mode = "active" /\ wake = FALSE /\ active = None
    /\ phase = [r \in Runs |-> "unused"]
    /\ permit = [a \in Actors |-> None] /\ up = Actors
    /\ starts = [r \in Runs |-> 0] /\ billed = [r \in Runs |-> 0]
    /\ cash = Capacity

Wake ==
    /\ mode # "ended" /\ wake' = TRUE
    /\ UNCHANGED <<mode,active,phase,permit,up,starts,billed,cash>>
Admit(r) ==
    /\ up # {} /\ mode = "active" /\ wake /\ active = None
    /\ phase[r] = "unused" /\ cash >= Reserve
    /\ active' = r /\ wake' = FALSE /\ cash' = cash - Reserve
    /\ phase' = [phase EXCEPT ![r] = "reserved"]
    /\ UNCHANGED <<mode,permit,up,starts,billed>>
Claim(a,r) ==
    /\ a \in up /\ mode = "active" /\ r = active /\ phase[r] = "reserved"
    /\ phase' = [phase EXCEPT ![r] = "claimed"]
    /\ permit' = [permit EXCEPT ![a] = r]
    /\ UNCHANGED <<mode,wake,active,up,starts,billed,cash>>
Launch(a,r) ==
    /\ a \in up /\ permit[a] = r
    /\ starts' = [starts EXCEPT ![r] = @ + 1]
    /\ permit' = IF Flaw = "reuse_permit" THEN permit ELSE [permit EXCEPT ![a] = None]
    /\ UNCHANGED <<mode,wake,active,phase,up,billed,cash>>
\* The immutable wrapper receipt elects either a start or an unstarted-pass fence.
FenceUnstarted(r) ==
    /\ up # {} /\ active = r /\ phase[r] = "claimed" /\ starts[r] = 0
    /\ phase' = [phase EXCEPT ![r] = "cancelled"] /\ active' = None
    /\ permit' = IF Flaw = "keep_fenced_permit" THEN permit
                 ELSE [a \in Actors |-> IF permit[a] = r THEN None ELSE permit[a]]
    /\ cash' = cash + Reserve /\ wake' = (mode # "ended")
    /\ UNCHANGED <<mode,up,starts,billed>>
Crash(a) ==
    /\ a \in up /\ up' = up \ {a}
    /\ permit' = [permit EXCEPT ![a] = None]
    /\ UNCHANGED <<mode,wake,active,phase,starts,billed,cash>>
Restart(a) ==
    /\ a \notin up /\ up' = up \cup {a}
    /\ UNCHANGED <<mode,wake,active,phase,permit,starts,billed,cash>>

Stop(nextMode) ==
    /\ mode # "ended" /\ mode' = nextMode
    /\ IF active # None /\ phase[active] = "reserved"
       THEN /\ phase' = [phase EXCEPT ![active] = "cancelled"]
            /\ cash' = cash + Reserve /\ active' = None
            /\ wake' = (nextMode = "paused")
       ELSE /\ wake' = (wake /\ nextMode = "paused")
            /\ UNCHANGED <<phase,cash,active>>
    /\ UNCHANGED <<permit,up,starts,billed>>
Resume ==
    /\ mode = "paused" /\ mode' = "active"
    /\ UNCHANGED <<wake,active,phase,permit,up,starts,billed,cash>>
Finish(r) ==
    /\ r = active /\ phase[r] = "claimed" /\ starts[r] = 1
    /\ phase' = [phase EXCEPT ![r] = "finished"]
    /\ UNCHANGED <<mode,wake,active,permit,up,starts,billed,cash>>
Estimate(r) ==
    /\ up # {} /\ phase[r] = "finished" /\ active = r
    /\ phase' = [phase EXCEPT ![r] = "estimated"] /\ active' = None
    /\ UNCHANGED <<mode,wake,permit,up,starts,billed,cash>>
Measure(r,usage) ==
    /\ up # {} /\ phase[r] \in {"finished","estimated"}
    /\ phase' = [phase EXCEPT ![r] = "measured"]
    /\ billed' = [billed EXCEPT ![r] = usage]
    /\ cash' = cash + Reserve - usage
    /\ active' = IF active = r THEN None ELSE active
    /\ UNCHANGED <<mode,wake,permit,up,starts>>

Next ==
    \/ Wake \/ Resume \/ \E m \in {"paused","ended"} : Stop(m)
    \/ \E a \in Actors : Crash(a) \/ Restart(a)
    \/ \E r \in Runs :
        \/ Admit(r) \/ Finish(r) \/ Estimate(r) \/ FenceUnstarted(r)
        \/ \E a \in Actors : Claim(a,r) \/ Launch(a,r)
        \/ \E usage \in 0..(Reserve+1) : Measure(r,usage)

Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ mode \in {"active","paused","ended"} /\ wake \in BOOLEAN
    /\ active \in Runs \cup {None} /\ phase \in [Runs -> Phases]
    /\ permit \in [Actors -> Runs \cup {None}] /\ up \subseteq Actors
    /\ starts \in [Runs -> Nat] /\ billed \in [Runs -> 0..(Reserve+1)] /\ cash \in Int
SingleActive == {r \in Runs : phase[r] \in Open} = (IF active = None THEN {} ELSE {active})
SingleStart == \A r \in Runs : starts[r] <= 1
CancellationIsFinal == \A r \in Runs : phase[r] = "cancelled" => starts[r] = 0
\* Witness the choice between launching and fencing the same claimed pass.
NoLaunchFenceRace ==
    ~(\E a \in Actors, r \in Runs : ENABLED Launch(a,r) /\ ENABLED FenceUnstarted(r))
ReadyOnlyWhileActive == \A r \in Runs : phase[r] = "reserved" => mode = "active"
NoFutureWakeAfterEnd == mode = "ended" => ~wake
\* Sum finite usage classes without choosing an iteration order over run IDs.
RECURSIVE Total(_)
Total(S) == IF S = {} THEN 0 ELSE LET r == CHOOSE id \in S : TRUE
                                IN billed[r] + Total(S \ {r})
FuelConservation ==
    cash + Reserve * Cardinality({r \in Runs : phase[r] \in (Open \cup {"estimated"})})
         + Total(Runs) = Capacity
=============================================================================
