------------------------ MODULE MissionActorSupervision ------------------------
(*
 * Supervision of the mission actor's children.
 *
 * The daemon is the root supervisor. Mission P is a child of the root; it has a
 * session S and a child mission Q, and Q has a session T. A session is a process
 * with a generation; each start or restart makes a new generation. Everything
 * that happens to a child arrives at its parent as an entry in the parent's
 * mailbox: a session exiting (finished, failed, or stopped), a stall timer
 * firing, and, after a daemon restart, a session the daemon can no longer see
 * (lost). A lost session's process may still be running. A transient session is
 * restarted by its parent's supervision rule after `failed` or `lost`, within a
 * restart limit and while fuel lasts; each start costs one unit of fuel. Only a
 * kept mission restarts a child: P is kept and Q is not, so T never restarts.
 * A lost session whose process is not observed gone within 120 seconds is
 * handed to the root, whose supervision Decision stops it, while its parent is
 * active as well as when it ends.
 *
 * A start, first or restart, is planned by a step of the parent and carried out
 * later by the executor, so the parent can begin to end in between. Two guards
 * cover that window: the step that begins the end fails the parent's planned
 * starts, and the executor checks that the parent is active when it starts.
 * A lost session is restarted only when its old process is observed gone: the
 * process has ended or its wrapper acknowledged the stop. Fencing the old
 * generation (refusing its reports) does not count, because a fenced wrapper
 * runs until its next report is refused. The model's "observed gone" is exact.
 *
 * The person may end P. Ending stops P's sessions, sends Q its own ending, and
 * waits for every child to exit. A stop may never be observed (the signal was
 * sent and no exit came back). When the wait times out, a child that has not
 * exited is handed to the root with a supervision Decision, never left under an
 * ended parent. A lost session that is not restarted stays `lost`, not
 * `exited`, until the daemon observes that its process is gone. A mission ends
 * only when no entry about its children is pending: the hand-over at the end
 * of the wait takes every child with a pending entry, and its entries, to the
 * root.
 *
 * `Flaw` selects a liar configuration:
 *   "none"                  the design as modelled
 *   "restart_on_fence"      a lost session is restarted once its old
 *                           generation is fenced, though its process may run
 *   "restart_while_ending"  a restart is planned while the parent is ending,
 *                           and the executor does not check the parent
 *   "start_while_ending"    a first start is planned while the parent is
 *                           ending, and the executor does not check the parent
 *   "unguarded_start"       beginning the end does not fail planned starts,
 *                           and the executor does not check the parent
 *   "no_fuel_check"         starts are planned and made with no fuel left
 *   "lose_twice"            a generation can be reported lost twice
 *   "no_handover"           at the end of the wait, a parent ends with children
 *                           that have not exited
 *   "no_limit"              the restart limit is not checked
 *   "lost_is_exited"        a lost session that is not restarted is recorded
 *                           exited at once, though its process may still run
 *   "restart_unkept"        a mission that is not kept restarts its children
 *   "end_with_pending"      a mission ends with entries about its children
 *                           pending, which no one then takes
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxRestarts,  \* Restarts per session, e.g. 2
    Fuel,         \* Fuel units for starts, e.g. 3
    MaxGen,       \* Bound on generations per session, for finite checking
    Flaw

Sessions == {"S", "T"}
Missions == {"P", "Q"}
Children == Sessions \cup {"Q"}
Root == "root"
HomeOf == [c \in Children |-> IF c = "T" THEN "Q" ELSE "P"]
Kept == {"P"}
Reasons == {"finished", "failed", "stopped", "lost"}

VARIABLES
    mstatus,    \* [Missions -> {"active", "ending", "ended"}]
    parent,     \* [Children -> Missions \cup {Root}]
    row,        \* [Sessions -> {"none", "running", "lost", "exited"}]: the child row
    gen,        \* [Sessions -> Nat]: the row's current generation
    restarts,   \* [Sessions -> Nat]
    fuel,       \* fuel left
    alive,      \* the world: [Sessions -> SUBSET 1..MaxGen], running processes
    stopping,   \* the world: stop signals sent and not yet acted on, <<s, g>>
    inbox,      \* entries waiting for a parent: <<child, gen, kind>>
    seen,       \* entries ever delivered, to check each is delivered once
    late,       \* starts made while the parent was not active
    plan,       \* [Sessions -> {"none", "first", "restart"}]: a planned start
    fenced      \* generations whose reports are refused, <<s, g>>

vars == <<mstatus, parent, row, gen, restarts, fuel, alive, stopping, inbox, seen, late,
          plan, fenced>>
side == <<plan, fenced>>

Init ==
    /\ mstatus = [m \in Missions |-> "active"]
    /\ parent = HomeOf
    /\ row = [s \in Sessions |-> "none"]
    /\ gen = [s \in Sessions |-> 0]
    /\ restarts = [s \in Sessions |-> 0]
    /\ fuel = Fuel
    /\ alive = [s \in Sessions |-> {}]
    /\ stopping = {}
    /\ inbox = {}
    /\ seen = {}
    /\ late = 0
    /\ plan = [s \in Sessions |-> "none"]
    /\ fenced = {}

Deliver(e) ==
    /\ inbox' = inbox \cup {e}
    /\ seen' = seen \cup {e}

FuelOK == Flaw = "no_fuel_check" \/ fuel > 0
ExecutorChecks == Flaw \notin {"restart_while_ending", "start_while_ending", "unguarded_start"}

\* A step of the parent plans the session's first start.
PlanFirst(s) ==
    /\ parent[s] # Root
    /\ IF Flaw = "start_while_ending"
       THEN mstatus[parent[s]] \in {"active", "ending"}
       ELSE mstatus[parent[s]] = "active"
    /\ row[s] = "none" /\ plan[s] = "none" /\ FuelOK
    /\ plan' = [plan EXCEPT ![s] = "first"]
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, alive, stopping, inbox,
                   seen, late, fenced>>

\* The executor carries out a planned start, after checking that the parent is
\* active and fuel is left. A start that fails its check is recorded and dropped.
StartPlanned(s) ==
    /\ plan[s] # "none"
    /\ plan' = [plan EXCEPT ![s] = "none"]
    /\ IF /\ parent[s] # Root /\ FuelOK /\ gen[s] < MaxGen
          /\ ~ExecutorChecks \/ mstatus[parent[s]] = "active"
       THEN /\ row' = [row EXCEPT ![s] = "running"]
            /\ gen' = [gen EXCEPT ![s] = @ + 1]
            /\ alive' = [alive EXCEPT ![s] = @ \cup {gen[s] + 1}]
            /\ fuel' = fuel - 1
            /\ late' = IF parent[s] # Root /\ mstatus[parent[s]] = "active"
                        THEN late ELSE late + 1
       ELSE /\ row' = [row EXCEPT ![s] = "exited"]
            /\ UNCHANGED <<gen, alive, fuel, late>>
    /\ UNCHANGED <<mstatus, parent, restarts, stopping, inbox, seen, fenced>>

\* A process exits by itself. A report from an old generation is ignored.
Exit(s, g, reason) ==
    /\ g \in alive[s]
    /\ reason \in {"finished", "failed"}
    /\ alive' = [alive EXCEPT ![s] = @ \ {g}]
    /\ IF row[s] = "running" /\ gen[s] = g /\ ~\E r \in Reasons : <<s, g, "exited", r>> \in seen
       THEN Deliver(<<s, g, "exited", reason>>)
       ELSE UNCHANGED <<inbox, seen>>
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, stopping, late, side>>

\* After a daemon restart, a running session it cannot see is reported lost.
\* Its process may or may not still be running.
Lose(s) ==
    /\ row[s] = "running"
    /\ Flaw = "lose_twice" \/ ~\E r \in Reasons : <<s, gen[s], "exited", r>> \in seen
    /\ Deliver(<<s, gen[s], "exited", "lost">>)
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, alive, stopping, late, side>>

\* The kernel fences a lost generation: its reports are refused from now on.
\* Its process may keep running until it next reports.
Fence(s) ==
    /\ row[s] \in {"running", "lost"} /\ gen[s] > 0
    /\ <<s, gen[s], "exited", "lost">> \in seen
    /\ <<s, gen[s]>> \notin fenced
    /\ fenced' = fenced \cup {<<s, gen[s]>>}
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, alive, stopping, inbox,
                   seen, late, plan>>

\* A stall timer fires for a running session: an entry, never an action.
Stall(s) ==
    /\ row[s] = "running"
    /\ <<s, gen[s], "stalled", "none">> \notin seen
    /\ Deliver(<<s, gen[s], "stalled", "none">>)
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, alive, stopping, late, side>>

\* A stop signal acts on a process, which then exits as stopped.
StopLands(s, g) ==
    /\ <<s, g>> \in stopping
    /\ stopping' = stopping \ {<<s, g>>}
    /\ g \in alive[s]
    /\ alive' = [alive EXCEPT ![s] = @ \ {g}]
    /\ IF row[s] = "running" /\ gen[s] = g /\ ~\E r \in Reasons : <<s, g, "exited", r>> \in seen
       THEN Deliver(<<s, g, "exited", "stopped">>)
       ELSE UNCHANGED <<inbox, seen>>
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, late, side>>

SendStop(s) ==
    /\ stopping' = stopping \cup {<<s, g>> : g \in alive[s]}

MayRestart(s, reason) ==
    /\ reason \in {"failed", "lost"}
    /\ Flaw = "no_limit" \/ restarts[s] < MaxRestarts
    /\ FuelOK /\ gen[s] < MaxGen
    /\ parent[s] # Root
    /\ parent[s] \in Kept \/ Flaw = "restart_unkept"
    /\ IF Flaw = "restart_while_ending"
       THEN mstatus[parent[s]] \in {"active", "ending"}
       ELSE mstatus[parent[s]] = "active"
    \* After `lost`, restart only when the old process is observed gone.
    /\ reason = "lost" =>
         IF Flaw = "restart_on_fence" THEN <<s, gen[s]>> \in fenced ELSE alive[s] = {}

\* The parent takes one entry about a session (the kernel's supervision rule,
\* then the mission's rule that stops a stalled session). The root takes the
\* entries of a session handed to it, and never restarts it.
Handle(e) ==
    /\ e \in inbox
    /\ inbox' = inbox \ {e}
    /\ LET s == e[1] IN
       /\ IF e[3] = "stalled"
          THEN /\ IF e[2] = gen[s] /\ row[s] = "running" THEN SendStop(s)
                  ELSE UNCHANGED stopping
               /\ UNCHANGED <<row, restarts, plan>>
          ELSE IF e[2] # gen[s] \/ row[s] # "running" \/ plan[s] # "none"
          THEN UNCHANGED <<row, restarts, stopping, plan>>
          ELSE IF MayRestart(s, e[4])
          THEN /\ plan' = [plan EXCEPT ![s] = "restart"]
               /\ restarts' = [restarts EXCEPT ![s] = @ + 1]
               /\ UNCHANGED <<row, stopping>>
          ELSE /\ row' = [row EXCEPT ![s] = IF e[4] = "lost" /\ Flaw # "lost_is_exited"
                                               THEN "lost" ELSE "exited"]
               /\ UNCHANGED <<restarts, stopping, plan>>
    /\ UNCHANGED <<mstatus, parent, seen, gen, fuel, alive, late, fenced>>

\* A lost session is recorded exited only once its process is observed gone.
ObserveGone(s) ==
    /\ row[s] = "lost" /\ alive[s] = {}
    /\ row' = [row EXCEPT ![s] = "exited"]
    /\ UNCHANGED <<mstatus, parent, gen, restarts, fuel, alive, stopping, inbox, seen, late,
                   side>>

\* A lost session not observed gone within 120 seconds, in a mission that is
\* active, is handed to the root.
HandLost(s) ==
    /\ row[s] = "lost" /\ alive[s] # {}
    /\ parent[s] # Root
    /\ mstatus[parent[s]] = "active"
    /\ parent' = [parent EXCEPT ![s] = Root]
    /\ UNCHANGED <<mstatus, row, gen, restarts, fuel, alive, stopping, inbox, seen, late,
                   side>>

\* The root's supervision Decision for a session handed to it stops it again.
RootStops(s) ==
    /\ parent[s] = Root
    /\ alive[s] # {}
    /\ SendStop(s)
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, alive, inbox, seen, late,
                   side>>

\* The person ends P; P ending ends Q. Ending stops the mission's sessions and
\* fails its planned starts in the same step.
BeginEnd(m) ==
    /\ mstatus[m] = "active"
    /\ m = "P" \/ mstatus["P"] # "active"
    /\ mstatus' = [mstatus EXCEPT ![m] = "ending"]
    /\ stopping' = stopping \cup UNION {{<<s, g>> : g \in alive[s]} :
                                         s \in {x \in Sessions : parent[x] = m}}
    /\ plan' = IF Flaw = "unguarded_start" THEN plan
               ELSE [s \in Sessions |-> IF parent[s] = m THEN "none" ELSE plan[s]]
    /\ row' = IF Flaw = "unguarded_start" THEN row
              ELSE [s \in Sessions |-> IF parent[s] = m /\ plan[s] # "none"
                                       THEN "exited" ELSE row[s]]
    /\ UNCHANGED <<parent, gen, restarts, fuel, alive, inbox, seen, late, fenced>>

ChildrenOf(m) == {c \in Children : parent[c] = m}
Settled(c) == IF c \in Sessions THEN row[c] \in {"none", "exited"} /\ plan[c] = "none"
              ELSE mstatus[c] = "ended"

\* Every child has exited: the mission ends.
FinishEnd(m) ==
    /\ mstatus[m] = "ending"
    /\ \A c \in ChildrenOf(m) : Settled(c)
    /\ Flaw = "end_with_pending" \/ \A e \in inbox : parent[e[1]] # m
    /\ mstatus' = [mstatus EXCEPT ![m] = "ended"]
    /\ UNCHANGED <<parent, row, gen, restarts, fuel, alive, stopping, inbox, seen, late,
                   side>>

Pending(c) == \E e \in inbox : e[1] = c
Handed(c) == ~Settled(c) \/ (Pending(c) /\ Flaw # "end_with_pending")

\* The wait times out: children that have not exited, and children with
\* pending entries, go to the root with their entries.
TimeOut(m) ==
    /\ mstatus[m] = "ending"
    /\ \E c \in ChildrenOf(m) : ~Settled(c)
    /\ mstatus' = [mstatus EXCEPT ![m] = "ended"]
    /\ parent' = IF Flaw = "no_handover" THEN parent
                 ELSE [c \in Children |-> IF parent[c] = m /\ Handed(c) THEN Root ELSE parent[c]]
    /\ UNCHANGED <<row, gen, restarts, fuel, alive, stopping, inbox, seen, late, side>>

Next ==
    \/ \E s \in Sessions : PlanFirst(s) \/ StartPlanned(s) \/ Lose(s) \/ Fence(s)
                          \/ Stall(s) \/ RootStops(s) \/ ObserveGone(s) \/ HandLost(s)
    \/ \E s \in Sessions, g \in 1..MaxGen, r \in {"finished", "failed"} : Exit(s, g, r)
    \/ \E p \in stopping : StopLands(p[1], p[2])
    \/ \E e \in inbox : Handle(e)
    \/ \E m \in Missions : BeginEnd(m) \/ FinishEnd(m) \/ TimeOut(m)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ mstatus \in [Missions -> {"active", "ending", "ended"}]
    /\ parent \in [Children -> Missions \cup {Root}]
    /\ row \in [Sessions -> {"none", "running", "lost", "exited"}]
    /\ fuel \in Int

\* No child is left under an ended parent: its sessions have exited and run no
\* process, and its child missions have ended.
NoOrphan ==
    \A c \in Children :
        (parent[c] # Root /\ mstatus[parent[c]] = "ended") =>
            IF c \in Sessions THEN row[c] # "running" /\ alive[c] = {}
            ELSE mstatus[c] = "ended"

\* A session never runs as two processes at once.
OneLiveGeneration ==
    \A s \in Sessions : Cardinality(alive[s]) <= 1

\* Restarts stay within the limit, and fuel is never overdrawn.
RestartBound ==
    /\ \A s \in Sessions : restarts[s] <= MaxRestarts
    /\ fuel >= 0

\* No session is started or restarted once its parent has begun to end.
NoStartWhileEnding == late = 0

\* A mission that is not kept never restarts a child.
NoRestartUnlessKept ==
    \A s \in Sessions : HomeOf[s] \notin Kept => restarts[s] = 0

\* No entry about a child waits for a mission that has ended.
NoPendingAfterEnd ==
    \A e \in inbox : parent[e[1]] # Root => mstatus[parent[e[1]]] # "ended"

\* Each child change is delivered once per generation.
ExitOnce ==
    \A s \in Sessions, g \in 1..MaxGen :
        Cardinality({r \in Reasons : <<s, g, "exited", r>> \in seen}) <= 1
=============================================================================
