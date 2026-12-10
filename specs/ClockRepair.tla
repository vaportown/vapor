---------------------------- MODULE ClockRepair ----------------------------
(*
 * The repair for a person whose stamps already run ahead.
 *
 * A member signs a `clock_repair` group version: the repair stamp `R` and, for
 * each device, the item counter that device had reached (`Mark`). Every
 * replica holds the same signed version. An item is far when its stamp is
 * above `R + Bound` and its counter is at or below its device's mark. Each
 * replica sorts a far item by a repaired key computed from its signed stamp
 * and the marker; no signed stamp is rewritten. Replicas keep only the winning
 * write of a field, so one that has dropped a loser cannot sort it again.
 *
 * A stamp is <<millisecond, counter>>, and a key is a tuple compared in order.
 * An ordinary item sorts by <<ms, counter, device, ms, counter, device,
 * value>>. `Rule` selects the repaired key of a far item:
 *   "max"         <<R + Bound, CMax, WMax, ms, counter, device, value>>: the
 *                 top of millisecond R + Bound, above every ordinary write in
 *                 it, the original stamp kept as the next key; repaired
 *                 clocks start at R + Bound + 1 (the rule);
 *   "max_same_ms" a mutant: the same key, with repaired clocks left in
 *                 millisecond R + Bound;
 *   "min"         the earlier rule: <<R + Bound, 0, 0, ms, counter, device,
 *                 value>>, the bottom of millisecond R + Bound;
 *   "keep_parts"  a mutant: <<R + Bound, counter, device, ...>>, the
 *                 original counter and device parts kept in place of 0;
 *   "as_written"  the first rule: <<R, 0, 0, value, device, 0, 0>>, so two
 *                 far items tie at R and the larger value wins;
 *   "none"        a mutant: no repair.
 * `Marking` = "marker" uses the signed counters; the mutant "stamp_only"
 * counts every item stamped above R + Bound as far.
 *
 * Items 1 and 2 are far: item 2 is the later one but holds the smaller value
 * and comes from the device that sorts lower. Item 3 is an ordinary write in
 * millisecond R + Bound - Edge: with Edge = 0 it falls in the repair's own
 * millisecond, where the minimal repaired key sorts below it. After the
 * repair, device 3 writes item 4 on its repaired clock (millisecond
 * R + Bound + 1 under "max", R + Bound under the other rules), and device 1
 * writes item 5 once wall time has passed R + Bound.
 *)
EXTENDS Integers, FiniteSets

CONSTANTS Replicas, Rule, Marking, R, Bound, Edge

Mark == [w \in 1..3 |-> 1]

\* Above every counter and device in Items.
CMax == 9
WMax == 9

Clock4 == IF Rule = "max" THEN R + Bound + 1 ELSE R + Bound

Items ==
    { [id |-> 1, w |-> 2, n |-> 1, ms |-> R + Bound + 5, c |-> 5, v |-> 2],
      [id |-> 2, w |-> 1, n |-> 1, ms |-> R + Bound + 6, c |-> 5, v |-> 1],
      [id |-> 3, w |-> 3, n |-> 1, ms |-> R + Bound - Edge, c |-> 0, v |-> 3],
      [id |-> 4, w |-> 3, n |-> 2, ms |-> Clock4, c |-> 1, v |-> 4],
      [id |-> 5, w |-> 1, n |-> 2, ms |-> R + Bound + 2, c |-> 0, v |-> 5] }

PostRepair == {4, 5}

Item(i) == CHOOSE it \in Items : it.id = i

Far(it) ==
    /\ it.ms > R + Bound
    /\ Marking = "marker" => it.n <= Mark[it.w]

Plain(it) == <<it.ms, it.c, it.w, it.ms, it.c, it.w, it.v>>

\* The comparison key of an item at a replica, before or after its repair.
Key(it, repaired) ==
    IF Rule # "none" /\ repaired /\ Far(it)
    THEN CASE Rule \in {"max", "max_same_ms"} ->
                <<R + Bound, CMax, WMax, it.ms, it.c, it.w, it.v>>
           [] Rule = "min" -> <<R + Bound, 0, 0, it.ms, it.c, it.w, it.v>>
           [] Rule = "keep_parts" -> <<R + Bound, it.c, it.w, it.ms, it.c, it.w, it.v>>
           [] Rule = "as_written" -> <<R, 0, 0, it.v, it.w, 0, 0>>
    ELSE IF Rule = "as_written" THEN <<it.ms, it.c, 0, it.v, it.w, 0, 0>>
    ELSE Plain(it)

RECURSIVE LexGt(_, _, _)
LexGt(a, b, n) ==
    IF n > 7 THEN FALSE
    ELSE IF a[n] # b[n] THEN a[n] > b[n] ELSE LexGt(a, b, n + 1)

VARIABLES published, repaired, recv, win, written
vars == <<published, repaired, recv, win, written>>

Init ==
    /\ published = FALSE
    /\ repaired = [d \in Replicas |-> FALSE]
    /\ recv = [d \in Replicas |-> {}]
    /\ win = [d \in Replicas |-> 0]
    /\ written = {}

Publish ==
    /\ ~published /\ published' = TRUE
    /\ UNCHANGED <<repaired, recv, win, written>>

Repair(d) ==
    /\ published /\ ~repaired[d]
    /\ repaired' = [repaired EXCEPT ![d] = TRUE]
    /\ UNCHANGED <<published, recv, win, written>>

Take(d, i) ==
    /\ recv' = [recv EXCEPT ![d] = @ \cup {i}]
    /\ win' = [win EXCEPT ![d] =
                  IF @ = 0 \/ LexGt(Key(Item(i), repaired[d]),
                                    Key(Item(@), repaired[d]), 1)
                  THEN i ELSE @]

\* After the repair's publication a replica pulls only once it has repaired.
Deliver(d, i) ==
    /\ published => repaired[d]
    /\ i \in 1..3 \/ i \in written
    /\ i \notin recv[d]
    /\ Take(d, i)
    /\ UNCHANGED <<published, repaired, written>>

\* A replica that repaired makes one of the writes after the repair.
Write(d, i) ==
    /\ repaired[d] /\ i \in PostRepair \ written
    /\ written' = written \cup {i}
    /\ Take(d, i)
    /\ UNCHANGED <<published, repaired>>

Next ==
    \/ Publish
    \/ \E d \in Replicas : Repair(d)
    \/ \E d \in Replicas, i \in 1..5 : Deliver(d, i) \/ Write(d, i)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Replicas that repaired and received the same items, before or after the
\* repair, show the same value.
RepairConverges ==
    \A d, e \in Replicas :
        (repaired[d] /\ repaired[e] /\ recv[d] = recv[e]) => win[d] = win[e]

\* The repair keeps the order of the items it found: when one from before the
\* repair wins, it is the one that wins on the original stamps.
RepairKeepsOrder ==
    \A d \in Replicas :
        win[d] \in 1..3 =>
            \A i \in recv[d] \cap 1..3 : i # win[d] =>
                LexGt(Plain(Item(win[d])), Plain(Item(i)), 1)

\* An item written after the repair is never sorted as far.
NewNotFar == \A i \in written : ~Far(Item(i))

\* The first write after the repair beats every far value, even in the
\* repair's own millisecond.
PostRepairWriteWins ==
    \A d \in Replicas :
        (repaired[d] /\ recv[d] \cap PostRepair # {}) => ~Far(Item(win[d]))

\* Witness, expected to fail: a repaired replica holds a far item.
NeverRepairedFar ==
    ~\E d \in Replicas : repaired[d] /\ \E i \in recv[d] : Far(Item(i))
=============================================================================
