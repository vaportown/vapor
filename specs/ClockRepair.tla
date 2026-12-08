---------------------------- MODULE ClockRepair ----------------------------
(*
 * The repair stamp for a person whose stamps already run ahead.
 *
 * Every client of that person runs a new build. The relay publishes one repair
 * stamp `R`. Each replica, before it pulls anything after the publication,
 * rewrites every stamp above `R + Bound` that it holds, and the relay rewrites
 * its stored copies and changelog the same way. Replicas keep only the winning
 * write of a field (last writer wins), so a replica that has discarded a write
 * cannot rewrite it.
 *
 * `Rule` selects the rewrite:
 *   "as_written"  a stamp above R + Bound becomes R, keeping its device part;
 *                 two rewritten writes to one field tie at R and the larger
 *                 value wins, then the device part.
 *   "proposed"    a stamp above R + Bound becomes R + Bound, and keeps its
 *                 original stamp as the next key, so rewritten writes keep
 *                 their order among themselves and above every write at or
 *                 below R + Bound, while any write stamped later wins.
 *
 * Items 1 and 2 are far ahead; item 2 is the later one but holds the smaller
 * value and comes from the device that sorts lower. Item 3 is an ordinary write at R + Bound.
 *)
EXTENDS Integers, FiniteSets

CONSTANTS Replicas, Rule, R, Bound

Items ==
    { [id |-> 1, w |-> 2, h |-> 8, v |-> 2],
      [id |-> 2, w |-> 1, h |-> 9, v |-> 1],
      [id |-> 3, w |-> 1, h |-> 3, v |-> 3] }

Item(i) == CHOOSE it \in Items : it.id = i
Far(it) == it.h > R + Bound

\* The comparison key of a write, before or after the repair.
Key(it, repaired) ==
    IF repaired /\ Far(it)
    THEN IF Rule = "as_written" THEN <<R, 0, it.v, it.w>>
         ELSE <<R + Bound, it.h, it.w, it.v>>
    ELSE IF Rule = "as_written" THEN <<it.h, 0, it.v, it.w>>
    ELSE <<it.h, it.h, it.w, it.v>>

RECURSIVE LexGt(_, _, _)
LexGt(a, b, n) ==
    IF n > 4 THEN FALSE
    ELSE IF a[n] # b[n] THEN a[n] > b[n] ELSE LexGt(a, b, n + 1)

VARIABLES published, repaired, recv, win
vars == <<published, repaired, recv, win>>

Init ==
    /\ published = FALSE
    /\ repaired = [d \in Replicas |-> FALSE]
    /\ recv = [d \in Replicas |-> {}]
    /\ win = [d \in Replicas |-> 0]

Publish ==
    /\ ~published /\ published' = TRUE
    /\ UNCHANGED <<repaired, recv, win>>

Repair(d) ==
    /\ published /\ ~repaired[d]
    /\ repaired' = [repaired EXCEPT ![d] = TRUE]
    /\ UNCHANGED <<published, recv, win>>

\* After the publication a replica pulls only once it has repaired, and the
\* relay serves rewritten stamps.
Deliver(d, i) ==
    /\ published => repaired[d]
    /\ recv' = [recv EXCEPT ![d] = @ \cup {i}]
    /\ win' = [win EXCEPT ![d] =
                  IF @ = 0 \/ LexGt(Key(Item(i), repaired[d]),
                                    Key(Item(@), repaired[d]), 1)
                  THEN i ELSE @]
    /\ UNCHANGED <<published, repaired>>

Next ==
    \/ Publish
    \/ \E d \in Replicas : Repair(d)
    \/ \E d \in Replicas, i \in 1..3 : Deliver(d, i)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Replicas that repaired and received the same writes show the same value.
RepairConverges ==
    \A d, e \in Replicas :
        (repaired[d] /\ repaired[e] /\ recv[d] = recv[e]) => win[d] = win[e]

\* The repair keeps the order of every write it found: a replica's winner is
\* the write that wins on the original stamps among what it received.
RepairKeepsOrder ==
    \A d \in Replicas :
        recv[d] # {} =>
            \A i \in recv[d] : i # win[d] =>
                LexGt(Key(Item(win[d]), FALSE), Key(Item(i), FALSE), 1)
=============================================================================
