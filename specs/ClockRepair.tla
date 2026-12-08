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
 *   "none"        a mutant: no rewrite at all.
 *
 * A stamp counts as far ahead when the replica marks it at repair time
 * (`Marking` = "at_repair", the rule); the mutant "recompute" tests h > R +
 * Bound at every comparison, so it also rewrites writes made after the
 * repair. Replica "b" uses `LieR` as the repair stamp: equal to `R` when every
 * replica gets the one value the relay published, different for the mutant in
 * which the relay tells replicas different values.
 *
 * Items 1 and 2 are far ahead; item 2 is the later one but holds the smaller
 * value and comes from the device that sorts lower. Item 3 is an ordinary
 * write at R + Bound. Item 4 is a write a replica makes after its repair,
 * stamped from its repaired clock, R + Bound + 1.
 *)
EXTENDS Integers, FiniteSets

CONSTANTS Replicas, Rule, R, Bound, Marking, LieR

Items ==
    { [id |-> 1, w |-> 2, h |-> 8, v |-> 2],
      [id |-> 2, w |-> 1, h |-> 9, v |-> 1],
      [id |-> 3, w |-> 1, h |-> 3, v |-> 3],
      [id |-> 4, w |-> 3, h |-> R + Bound + 1, v |-> 4] }

Item(i) == CHOOSE it \in Items : it.id = i
Rof(d) == IF d = "b" THEN LieR ELSE R
Far(it, d) ==
    /\ it.h > Rof(d) + Bound
    /\ Marking = "at_repair" => it.id \in 1..3

\* The comparison key of a write at replica d, before or after its repair.
Key(it, repaired, d) ==
    IF Rule # "none" /\ repaired /\ Far(it, d)
    THEN IF Rule = "as_written" THEN <<Rof(d), 0, it.v, it.w>>
         ELSE <<Rof(d) + Bound, it.h, it.w, it.v>>
    ELSE IF Rule = "as_written" THEN <<it.h, 0, it.v, it.w>>
    ELSE <<it.h, it.h, it.w, it.v>>

RECURSIVE LexGt(_, _, _)
LexGt(a, b, n) ==
    IF n > 4 THEN FALSE
    ELSE IF a[n] # b[n] THEN a[n] > b[n] ELSE LexGt(a, b, n + 1)

VARIABLES published, repaired, recv, win, written
vars == <<published, repaired, recv, win, written>>

Init ==
    /\ published = FALSE
    /\ repaired = [d \in Replicas |-> FALSE]
    /\ recv = [d \in Replicas |-> {}]
    /\ win = [d \in Replicas |-> 0]
    /\ written = FALSE

Publish ==
    /\ ~published /\ published' = TRUE
    /\ UNCHANGED <<repaired, recv, win, written>>

Repair(d) ==
    /\ published /\ ~repaired[d]
    /\ repaired' = [repaired EXCEPT ![d] = TRUE]
    /\ UNCHANGED <<published, recv, win, written>>

\* After the publication a replica pulls only once it has repaired, and the
\* relay serves rewritten stamps.
Take(d, i) ==
    /\ recv' = [recv EXCEPT ![d] = @ \cup {i}]
    /\ win' = [win EXCEPT ![d] =
                  IF @ = 0 \/ LexGt(Key(Item(i), repaired[d], d),
                                    Key(Item(@), repaired[d], d), 1)
                  THEN i ELSE @]

Deliver(d, i) ==
    /\ published => repaired[d]
    /\ i \in 1..3 \/ (i = 4 /\ written)
    /\ Take(d, i)
    /\ UNCHANGED <<published, repaired, written>>

\* A replica that repaired writes the field.
Write(d) ==
    /\ repaired[d] /\ ~written
    /\ written' = TRUE
    /\ Take(d, 4)
    /\ UNCHANGED <<published, repaired>>

Next ==
    \/ Publish
    \/ \E d \in Replicas : Repair(d) \/ Write(d)
    \/ \E d \in Replicas, i \in 1..4 : Deliver(d, i)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Replicas that repaired and received the same writes show the same value.
RepairConverges ==
    \A d, e \in Replicas :
        (repaired[d] /\ repaired[e] /\ recv[d] = recv[e]) => win[d] = win[e]

\* The repair keeps the order of every write it found: when a write from
\* before the repair wins, it is the one that wins on the original stamps.
RepairKeepsOrder ==
    \A d \in Replicas :
        win[d] \in 1..3 =>
            \A i \in recv[d] \cap 1..3 : i # win[d] =>
                LexGt(<<Item(win[d]).h, Item(win[d]).w>>, <<Item(i).h, Item(i).w>>, 1)

\* The point of the repair: a write made after it beats every write the
\* repair found, on every replica that repaired.
PostRepairWriteWins ==
    \A d \in Replicas : (repaired[d] /\ 4 \in recv[d]) => win[d] = 4

\* Witness, expected to fail: a repaired replica holds a write the repair
\* rewrote.
NeverRewrote ==
    ~\E d \in Replicas : repaired[d] /\ \E i \in recv[d] : Far(Item(i), d)
=============================================================================
