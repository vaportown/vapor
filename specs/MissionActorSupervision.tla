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
 * restart limit and while fuel lasts; each start costs one unit of fuel.
 *
 * The person may end P. Ending stops P's sessions, sends Q its own ending, and
 * waits for every child to exit. A stop may never be observed (the signal was
 * sent and no exit came back). When the wait times out, a child that has not
 * exited is handed to the root with a supervision Decision, never left under an
 * ended parent. A lost session that is not restarted stays `lost`, not
 * `exited`, until the daemon observes that its process is gone.
 *
 * `Flaw` selects a liar configuration:
 *   "none"                  the design as modelled
 *   "restart_lost"          a lost session is restarted although its process
 *                           may still be running
 *   "restart_while_ending"  a failed session is restarted while its parent is
 *                           ending
 *   "no_handover"           at the end of the wait, a parent ends with children
 *                           that have not exited
 *   "no_limit"              the restart limit is not checked
 *   "lost_is_exited"        a lost session that is not restarted is recorded
 *                           exited at once, though its process may still run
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
    late        \* starts made while the parent was not active

vars == <<mstatus, parent, row, gen, restarts, fuel, alive, stopping, inbox, seen, late>>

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

Deliver(e) ==
    /\ inbox' = inbox \cup {e}
    /\ seen' = seen \cup {e}

\* A parent starts its session (first generation).
StartChild(s) ==
    /\ parent[s] # Root
    /\ mstatus[parent[s]] = "active"
    /\ row[s] = "none" /\ fuel > 0
    /\ row' = [row EXCEPT ![s] = "running"]
    /\ gen' = [gen EXCEPT ![s] = 1]
    /\ alive' = [alive EXCEPT ![s] = @ \cup {1}]
    /\ fuel' = fuel - 1
    /\ UNCHANGED <<mstatus, parent, restarts, stopping, inbox, seen, late>>

\* A process exits by itself. A report from an old generation is ignored.
Exit(s, g, reason) ==
    /\ g \in alive[s]
    /\ reason \in {"finished", "failed"}
    /\ alive' = [alive EXCEPT ![s] = @ \ {g}]
    /\ IF row[s] = "running" /\ gen[s] = g /\ ~\E r \in Reasons : <<s, g, "exited", r>> \in seen
       THEN Deliver(<<s, g, "exited", reason>>)
       ELSE UNCHANGED <<inbox, seen>>
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, stopping, late>>

\* After a daemon restart, a running session it cannot see is reported lost.
\* Its process may or may not still be running.
Lose(s) ==
    /\ row[s] = "running"
    /\ ~\E r \in Reasons : <<s, gen[s], "exited", r>> \in seen
    /\ Deliver(<<s, gen[s], "exited", "lost">>)
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, alive, stopping, late>>

\* A stall timer fires for a running session: an entry, never an action.
Stall(s) ==
    /\ row[s] = "running"
    /\ <<s, gen[s], "stalled", "none">> \notin seen
    /\ Deliver(<<s, gen[s], "stalled", "none">>)
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, alive, stopping, late>>

\* A stop signal acts on a process, which then exits as stopped.
StopLands(s, g) ==
    /\ <<s, g>> \in stopping
    /\ stopping' = stopping \ {<<s, g>>}
    /\ g \in alive[s]
    /\ alive' = [alive EXCEPT ![s] = @ \ {g}]
    /\ IF row[s] = "running" /\ gen[s] = g /\ ~\E r \in Reasons : <<s, g, "exited", r>> \in seen
       THEN Deliver(<<s, g, "exited", "stopped">>)
       ELSE UNCHANGED <<inbox, seen>>
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, late>>

SendStop(s) ==
    /\ stopping' = stopping \cup {<<s, g>> : g \in alive[s]}

MayRestart(s, reason) ==
    /\ reason \in {"failed", "lost"}
    /\ Flaw = "no_limit" \/ restarts[s] < MaxRestarts
    /\ fuel > 0 /\ gen[s] < MaxGen
    /\ parent[s] # Root
    /\ IF Flaw = "restart_while_ending"
       THEN mstatus[parent[s]] \in {"active", "ending"}
       ELSE mstatus[parent[s]] = "active"
    \* After `lost`, restart only when the old process is known to be gone.
    /\ reason = "lost" => (Flaw = "restart_lost" \/ alive[s] = {})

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
               /\ UNCHANGED <<row, gen, restarts, fuel, alive, late>>
          ELSE IF e[2] # gen[s] \/ row[s] # "running"
          THEN UNCHANGED <<row, gen, restarts, fuel, alive, stopping, late>>
          ELSE IF MayRestart(s, e[4])
          THEN /\ gen' = [gen EXCEPT ![s] = @ + 1]
               /\ alive' = [alive EXCEPT ![s] = @ \cup {gen[s] + 1}]
               /\ restarts' = [restarts EXCEPT ![s] = @ + 1]
               /\ fuel' = fuel - 1
               /\ late' = IF mstatus[parent[s]] = "active" THEN late ELSE late + 1
               /\ UNCHANGED <<row, stopping>>
          ELSE /\ row' = [row EXCEPT ![s] = IF e[4] = "lost" /\ Flaw # "lost_is_exited"
                                               THEN "lost" ELSE "exited"]
               /\ UNCHANGED <<gen, restarts, fuel, alive, stopping, late>>
    /\ UNCHANGED <<mstatus, parent, seen>>

\* A lost session is recorded exited only once its process is observed gone.
ObserveGone(s) ==
    /\ row[s] = "lost" /\ alive[s] = {}
    /\ row' = [row EXCEPT ![s] = "exited"]
    /\ UNCHANGED <<mstatus, parent, gen, restarts, fuel, alive, stopping, inbox, seen, late>>

\* The root's supervision Decision for a session handed to it stops it again.
RootStops(s) ==
    /\ parent[s] = Root
    /\ alive[s] # {}
    /\ SendStop(s)
    /\ UNCHANGED <<mstatus, parent, row, gen, restarts, fuel, alive, inbox, seen, late>>

\* The person ends P; P ending ends Q. Ending stops the mission's sessions.
BeginEnd(m) ==
    /\ mstatus[m] = "active"
    /\ m = "P" \/ mstatus["P"] # "active"
    /\ mstatus' = [mstatus EXCEPT ![m] = "ending"]
    /\ stopping' = stopping \cup UNION {{<<s, g>> : g \in alive[s]} :
                                         s \in {x \in Sessions : parent[x] = m}}
    /\ UNCHANGED <<parent, row, gen, restarts, fuel, alive, inbox, seen, late>>

ChildrenOf(m) == {c \in Children : parent[c] = m}
Settled(c) == IF c \in Sessions THEN row[c] \in {"none", "exited"} ELSE mstatus[c] = "ended"

\* Every child has exited: the mission ends.
FinishEnd(m) ==
    /\ mstatus[m] = "ending"
    /\ \A c \in ChildrenOf(m) : Settled(c)
    /\ \A e \in inbox : parent[e[1]] # m
    /\ mstatus' = [mstatus EXCEPT ![m] = "ended"]
    /\ UNCHANGED <<parent, row, gen, restarts, fuel, alive, stopping, inbox, seen, late>>

\* The wait times out: children that have not exited go to the root.
TimeOut(m) ==
    /\ mstatus[m] = "ending"
    /\ \E c \in ChildrenOf(m) : ~Settled(c)
    /\ mstatus' = [mstatus EXCEPT ![m] = "ended"]
    /\ parent' = IF Flaw = "no_handover" THEN parent
                 ELSE [c \in Children |-> IF parent[c] = m /\ ~Settled(c) THEN Root ELSE parent[c]]
    /\ UNCHANGED <<row, gen, restarts, fuel, alive, stopping, inbox, seen, late>>

Next ==
    \/ \E s \in Sessions : StartChild(s) \/ Lose(s) \/ Stall(s) \/ RootStops(s)
                          \/ ObserveGone(s)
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

\* Every child has exactly one parent, which is the root or a mission other
\* than itself, and the root never ends.
OneParent ==
    \A c \in Children : parent[c] \in (Missions \ {c}) \cup {Root}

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

\* Each child change is delivered once per generation.
ExitOnce ==
    \A s \in Sessions, g \in 1..MaxGen :
        Cardinality({r \in Reasons : <<s, g, "exited", r>> \in seen}) <= 1
=============================================================================
