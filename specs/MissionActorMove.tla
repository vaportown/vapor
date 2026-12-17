--------------------------- MODULE MissionActorMove ---------------------------
(*
 * Moving a session between missions: keep, move, and split.
 *
 * Session S starts as the only child of an ephemeral mission A. A move makes
 * any other mission that has not ended its parent, kept (B or C) or not (A,
 * before it ends); a split is a move into a new mission, so it is the same
 * transition here. Keeping a session renames its mission and
 * changes no parent, so it needs no model of its own.
 *
 * Events about S are appended to the event log at any time. The router follows
 * the log behind its own cursor and puts each event in the mailbox of the
 * mission whose stay covered the event's place in the log. A move is one
 * transaction: it checks that the parent is the one the person saw, changes
 * the parent, carries the entries about S still waiting in the old mailbox to
 * the new one in log order, closes the old stay and opens the new one at S's
 * first event the router has not passed (or the move's own event if it has
 * passed them all), fails the old parent's effects on S that were planned and
 * not started, and moves S's fuel reservation: an ephemeral mission holds
 * none, and a kept mission with a budget holds one for its session. So every
 * event about S that no mission has acted on yet is acted on by the mission
 * that holds S, and no move waits for S to fall quiet. The executor still
 * checks, when it starts an effect, that the mission is still S's parent; an
 * effect that fails the check is failed with reason `moved`. Here that check
 * guards nothing the carry has not already ruled out (the old mission never
 * handles an event about S after the move), so it has no liar of its own: the
 * "keep_planned" liar drops it together with the move's failing of planned
 * effects. The old mission
 * hears `child.left` and the new one `child.joined` when the router reaches the
 * move's event. An ephemeral mission with no child left finishes when it takes
 * `child.left`.
 *
 * `Flaw` selects a liar configuration:
 *   "none"           the design as modelled
 *   "drop_routed"    the router advances past a session event without enqueuing it
 *   "direct_left"    `child.left` and `child.joined` are written by the move's
 *                    own transaction, ahead of earlier events the router has
 *                    not reached
 *   "reversed_carry" the move carries the waiting events in reverse order
 *   "no_carry"       the move carries nothing and the new stay opens at the
 *                    move's own event: what the old mission had not acted on
 *                    stays with it
 *   "no_from_check"  a move does not check that the parent is still the one
 *                    the person saw
 *   "keep_planned"   the old parent's planned effects on S survive the move,
 *                    and the executor does not check the parent
 *   "keep_reserve"   the old parent's fuel reservation for S survives the move
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    NEvents,   \* Bound on events about S, e.g. 2
    NMoves,    \* Bound on moves, e.g. 2
    NSpend,    \* Bound on fuel units S spends, e.g. 2
    Flaw

Missions == {"A", "B", "C"}
Kept == {"B", "C"}

VARIABLES
    log,       \* the event log: <<"s">> (an event about S) or <<"moved", from, to>>
    parent,    \* the current parent of S
    stays,     \* set of [m, from, to]: to = 0 while open
    cursor,    \* the router's position in the log
    mailbox,   \* [Missions -> Seq(entries)]
    status,    \* [Missions -> {"active", "ended"}]
    handled,   \* set of <<mission, log position>> of events about S each handled
    dropped,   \* log positions of events about S that reached an ended mission
    planned,   \* missions with an effect on S planned and not started
    acted,     \* set of <<mission, parent at the time>> for effects carried out on S
    reserve,   \* [Missions -> 0..1]: a fuel reservation held for S
    charged,   \* [Missions -> Nat]: fuel S spent, charged to each mission
    spent,     \* fuel units S spent
    moves,     \* moves made
    strays     \* set of <<mission, log position>>: events about S a mission
               \* handled while it was not S's parent

vars == <<log, parent, stays, cursor, mailbox, status, handled, dropped, planned,
          acted, reserve, charged, spent, moves, strays>>

Init ==
    /\ log = <<>>
    /\ parent = "A"
    /\ stays = {[m |-> "A", from |-> 0, to |-> 0]}
    /\ cursor = 0
    /\ mailbox = [m \in Missions |-> <<>>]
    /\ status = [m \in Missions |-> "active"]
    /\ handled = {} /\ dropped = {}
    /\ planned = {}
    /\ acted = {}
    /\ reserve = [m \in Missions |-> 0]
    /\ charged = [m \in Missions |-> 0]
    /\ spent = 0
    /\ moves = 0
    /\ strays = {}

NSessionEvents == Cardinality({i \in 1..Len(log) : log[i][1] = "s"})

\* The mission whose stay covers log position q.
Owner(q) == CHOOSE m \in Missions :
                \E st \in stays : st.m = m /\ st.from < q /\ (st.to = 0 \/ q < st.to)

\* Something happens to S: an event in the log.
SessionEvent ==
    /\ NSessionEvents < NEvents
    /\ log' = Append(log, <<"s">>)
    /\ UNCHANGED <<parent, stays, cursor, mailbox, status, handled, dropped, planned,
                   acted, reserve, charged, spent, moves, strays>>

\* S spends a unit of fuel; it is charged to its current parent.
Spend ==
    /\ spent < NSpend
    /\ spent' = spent + 1
    /\ charged' = [charged EXCEPT ![parent] = @ + 1]
    /\ UNCHANGED <<log, parent, stays, cursor, mailbox, status, handled, dropped,
                   planned, acted, reserve, moves, strays>>

Enter(mb, m, e) == [mb EXCEPT ![m] = Append(@, e)]

Reverse(sq) == [i \in 1..Len(sq) |-> sq[Len(sq) - i + 1]]

\* The router takes the next log event.
Route ==
    /\ cursor < Len(log)
    /\ LET q == cursor + 1
           ev == log[q]
       IN IF ev[1] = "s"
          THEN LET m == Owner(q) IN
               IF status[m] = "ended"
               THEN /\ dropped' = dropped \cup {q}
                    /\ UNCHANGED mailbox
               ELSE /\ mailbox' = IF Flaw = "drop_routed" THEN mailbox
                                  ELSE Enter(mailbox, m, <<"s", q>>)
                    /\ UNCHANGED dropped
          ELSE IF Flaw = "direct_left"
          THEN UNCHANGED <<mailbox, dropped>>
          ELSE /\ mailbox' = Enter(Enter(mailbox, ev[2], <<"left", q>>), ev[3], <<"joined", q>>)
               /\ UNCHANGED dropped
    /\ cursor' = cursor + 1
    /\ UNCHANGED <<log, parent, stays, status, handled, planned, acted, reserve,
                   charged, spent, moves, strays>>

\* A mission takes the first entry in its mailbox. On an event about S that its
\* stay covered, it plans an effect on S (a prompt, say), even if S has moved
\* since. An ephemeral mission with no child left finishes on `child.left`.
Take(m) ==
    /\ status[m] = "active"
    /\ mailbox[m] # <<>>
    /\ LET e == Head(mailbox[m]) IN
       /\ mailbox' = [mailbox EXCEPT ![m] = Tail(@)]
       /\ IF e[1] = "s"
          THEN /\ handled' = handled \cup {<<m, e[2]>>}
               /\ planned' = planned \cup {m}
               /\ strays' = IF parent = m THEN strays ELSE strays \cup {<<m, e[2]>>}
               /\ UNCHANGED status
          ELSE IF e[1] = "left" /\ m \notin Kept /\ parent # m
          THEN /\ status' = [status EXCEPT ![m] = "ended"]
               /\ UNCHANGED <<handled, planned, strays>>
          ELSE UNCHANGED <<status, handled, planned, strays>>
    /\ UNCHANGED <<log, parent, stays, cursor, dropped, acted, reserve, charged,
                   spent, moves>>

\* Entries reaching an ended mission are dropped.
DropEnded(m) ==
    /\ status[m] = "ended"
    /\ mailbox[m] # <<>>
    /\ LET e == Head(mailbox[m]) IN
       /\ mailbox' = [mailbox EXCEPT ![m] = Tail(@)]
       /\ dropped' = IF e[1] = "s" THEN dropped \cup {e[2]} ELSE dropped
    /\ UNCHANGED <<log, parent, stays, cursor, status, handled, planned, acted,
                   reserve, charged, spent, moves, strays>>

\* The executor starts a planned effect on S, after checking that the mission
\* is still S's parent; otherwise the effect fails with reason `moved`.
StartEffect(m) ==
    /\ m \in planned
    /\ planned' = planned \ {m}
    /\ acted' = IF parent = m \/ Flaw = "keep_planned"
               THEN acted \cup {<<m, parent>>} ELSE acted
    /\ UNCHANGED <<log, parent, stays, cursor, mailbox, status, handled, dropped,
                   reserve, charged, spent, moves, strays>>

\* The person moves S from `seen` (the parent shown) to `to`.
Move(seen, to) ==
    /\ moves < NMoves
    /\ to # seen
    /\ status[to] = "active"
    /\ Flaw = "no_from_check" \/ parent = seen
    /\ LET q == Len(log) + 1
           \* Every event in this log is about S: the first one the router has
           \* not passed, or the move's own.
           b == IF Flaw = "no_carry" THEN q ELSE cursor + 1
           IsEvent(e) == e[1] = "s"
           waiting == SelectSeq(mailbox[seen], IsEvent)
           carried == CASE Flaw = "no_carry" -> <<>>
                        [] Flaw = "reversed_carry" -> Reverse(waiting)
                        [] OTHER -> waiting
           IsOther(e) == ~IsEvent(e)
           kept == IF Flaw = "no_carry" THEN mailbox[seen] ELSE SelectSeq(mailbox[seen], IsOther)
           carry == [mailbox EXCEPT ![seen] = kept, ![to] = @ \o carried]
       IN
       /\ log' = Append(log, <<"moved", seen, to>>)
       \* The old stay covers positions below b, the new one b and above.
       /\ stays' = {IF st.m = seen /\ st.to = 0 THEN [st EXCEPT !.to = b] ELSE st : st \in stays}
                   \cup {[m |-> to, from |-> b - 1, to |-> 0]}
       /\ parent' = to
       /\ planned' = IF Flaw = "keep_planned" THEN planned ELSE planned \ {seen}
       \* A kept target gives the session a reservation from its budget; an
       \* ephemeral one gives none.
       /\ reserve' = LET r == IF to \in Kept THEN 1 ELSE 0 IN
                     IF Flaw = "keep_reserve" THEN [reserve EXCEPT ![to] = r]
                     ELSE [reserve EXCEPT ![seen] = 0, ![to] = r]
       /\ mailbox' = IF Flaw = "direct_left"
                     THEN Enter(Enter(carry, seen, <<"left", q>>), to, <<"joined", q>>)
                     ELSE carry
    /\ moves' = moves + 1
    /\ UNCHANGED <<cursor, status, handled, dropped, acted, charged, spent, strays>>

Next ==
    \/ SessionEvent \/ Spend \/ Route
    \/ \E m \in Missions : Take(m) \/ DropEnded(m) \/ StartEffect(m)
    \/ \E s \in Missions, t \in Missions : Move(s, t)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ parent \in Missions
    /\ cursor \in 0..Len(log)
    /\ status \in [Missions -> {"active", "ended"}]

\* S has exactly one parent at every moment: one open stay, naming it.
OneParent ==
    /\ Cardinality({st \in stays : st.to = 0}) = 1
    /\ \A st \in stays : st.to = 0 => st.m = parent

\* Every event about S that the router passed went to exactly one mailbox,
\* and none was dropped.
EventsToOneMailbox ==
    /\ dropped = {}
    /\ \A q \in 1..cursor :
         log[q][1] = "s" =>
            Cardinality({m \in Missions : <<m, q>> \in handled
                                           \/ <<"s", q>> \in {mailbox[m][i] : i \in 1..Len(mailbox[m])}}) = 1

\* Witness the first session event arriving in its owner's mailbox.
NothingRouted ==
    cursor = 0 \/ log[1][1] # "s" \/ mailbox[Owner(1)] # <<<<"s", 1>>>>

\* A move carries with S every event about it that the old mission has not
\* acted on: no event about S is handled by a mission that no longer holds S.
MoveCarriesEntries ==
    strays = {}

\* Each mailbox holds S's events and its `child.joined` in log order, so the
\* mission that holds S takes what was carried, then what came after.
ChildEntriesInLogOrder ==
    \A m \in Missions :
        LET pos == [i \in 1..Len(mailbox[m]) |-> mailbox[m][i][2]]
            ours == {i \in 1..Len(mailbox[m]) : mailbox[m][i][1] \in {"s", "joined"}}
        IN \A i, j \in ours : i < j => pos[i] < pos[j]

\* Witness, for a configuration that must fail it: no event the router gave
\* one mission is handled by another, so the carry is never exercised.
NothingCarried ==
    \A m \in Missions, q \in 1..cursor : <<m, q>> \in handled => m = Owner(q)

\* An effect on S is carried out only by its parent at that moment.
ActsOnlyAsParent ==
    \A a \in acted : a[1] = a[2]

\* Fuel is never counted twice: one reservation for S at most, and every unit
\* spent is charged to exactly one mission.
FuelOnce ==
    /\ Cardinality({m \in Missions : reserve[m] > 0}) <= 1
    /\ charged["A"] + charged["B"] + charged["C"] = spent
=============================================================================
