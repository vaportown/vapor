------------------------------ MODULE Removal ------------------------------
(*
 * What a removed device can write after its removal, judged by the rule for signatures
 * over time.
 *
 * Members A and B and a device R sign synced data. R also owns the rows of its
 * host. A removes R by signing a group version stamped `removedAt`. From then
 * on the relay holds R's private keys (the worst case: a stolen device, or a
 * relay that colludes with it), and can deliver any item R ever signed, or
 * sign new ones with any stamp and fence, to any member, in any order, and can
 * hold back the removal version from B for as long as it likes.
 *
 * Three fields: "x" is a shared field (last writer wins by stamp), "o" is an
 * owned row of R's host (higher fence first, then stamp), and "s" is the
 * derived-text setting (generation first; odd means off).
 *
 * `Rule` selects how a member that holds the removal version judges R's items:
 *   "at_stamp"     valid when stamped before the removal plus the bound;
 *   "freeze_max"   also stamped at or below the highest stamp the remover had
 *                  seen from R, and for the setting only the row in force;
 *   "freeze_set"   only the items of R that the remover held, as committed to
 *                  by a digest in the removal version.
 * `Rejudge` says whether a member recomputes each field from everything it
 * received when it applies the removal version, or keeps what it accepted.
 *)
EXTENDS Integers, FiniteSets

CONSTANTS Rule, Rejudge, EpochStale, Bound, MaxT, MaxF, MaxItems

Members == {"A", "B", "R"}
Honest == {"A", "B"}
Fields == {"x", "o", "s"}

VARIABLES
    now,
    items,       \* [id, w, fld, h, f, e, after]; e = 1 old epoch, 2 new
    removedAt,   \* Stamp of the removal version, 0 before it
    frozenMax,   \* Highest stamp of R that A had seen when it removed R
    frozenSet,   \* Ids of R's items that A held when it removed R
    knows,       \* [Honest -> BOOLEAN] holds the removal version
    recv,        \* [Honest -> SUBSET ids]
    acc          \* [Honest -> [Fields -> id or 0]] accepted winner, kept
vars == <<now, items, removedAt, frozenMax, frozenSet, knows, recv, acc>>

Ids == {it.id : it \in items}
Item(i) == CHOOSE it \in items : it.id = i

\* Fence, then the hybrid clock stamp: its time, then its counter. Item ids rise
\* with every write and a writer has seen every lower id it received, so the
\* id stands for the counter (and makes stamps unique, as the device part does).
Key(it) == <<it.f, it.h, it.id, 0>>
RECURSIVE GtFrom(_, _, _)
GtFrom(a, b, n) == IF n > 4 THEN FALSE
                   ELSE IF a[n] # b[n] THEN a[n] > b[n] ELSE GtFrom(a, b, n + 1)
Gt(a, b) == GtFrom(a, b, 1)
Beats(i, j) == j = 0 \/ Gt(Key(Item(i)), Key(Item(j)))

\* An old-epoch item stamped after the removal plus the bound is refused.
FreshEpoch(it) == ~(it.e = 1 /\ removedAt # 0 /\ it.h > removedAt + Bound)

Valid(i, d) ==
    LET it == Item(i) IN
    \/ it.w # "R" /\ (knows[d] => FreshEpoch(it))
    \/ ~knows[d]
    \/ /\ Rule = "at_stamp"
       /\ it.h < removedAt + Bound
    \/ /\ Rule = "freeze_max"
       /\ it.h < removedAt + Bound
       /\ it.h <= frozenMax
       /\ it.fld = "s" => i \in frozenSet
    \/ /\ Rule = "freeze_set"
       /\ i \in frozenSet

\* The best valid item a member received for a field.
Best(d, fld) ==
    LET S == {i \in recv[d] : Item(i).fld = fld /\ Valid(i, d)}
    IN IF S = {} THEN 0 ELSE CHOOSE i \in S : \A j \in S : i = j \/ Beats(i, j)

Shown(d) == IF Rejudge THEN [fld \in Fields |-> Best(d, fld)] ELSE acc[d]

MaxStamp(S) == IF S = {} THEN 0 ELSE CHOOSE m \in S : \A x \in S : x <= m

Init ==
    /\ now = 1 /\ items = {} /\ removedAt = 0 /\ frozenMax = 0
    /\ frozenSet = {}
    /\ knows = [d \in Honest |-> FALSE]
    /\ recv = [d \in Honest |-> {}]
    /\ acc = [d \in Honest |-> [fld \in Fields |-> 0]]

Tick == /\ now < MaxT /\ now' = now + 1
        /\ UNCHANGED <<items, removedAt, frozenMax, frozenSet, knows, recv, acc>>

Accept(d, i) ==
    /\ recv' = [recv EXCEPT ![d] = @ \cup {i}]
    /\ acc' = [acc EXCEPT ![d][Item(i).fld] =
                  IF Valid(i, d) /\ Beats(i, @) THEN i ELSE @]

\* A member writes honestly at the present stamp. The setting and the owned
\* row take the next fence their writer knows; the shared field has none.
Write(w, fld) ==
    LET id == Cardinality(items) + 1
        f == IF fld = "x" THEN 0
             ELSE IF fld = "o" THEN MaxStamp({it.f : it \in {x \in items : x.fld = "o"}}) + 1
             ELSE MaxStamp({it.f : it \in {x \in items : x.fld = "s"}}) + 1
        \* A hybrid clock never falls behind a stamp its device has received;
        \* within one time step the counter (the id) orders the writes.
        seen == {Item(i).h : i \in IF w \in Honest THEN recv[w] ELSE {}}
        h == IF seen = {} THEN now ELSE IF MaxStamp(seen) > now THEN MaxStamp(seen) ELSE now
        e == IF w \in Honest /\ knows[w] THEN 2 ELSE 1
        it == [id |-> id, w |-> w, fld |-> fld, h |-> h, f |-> f, e |-> e, after |-> FALSE]
        \* The relay, which stores the group, answers epoch_stale to the writer.
        stale == EpochStale /\ w \in Honest /\ ~FreshEpoch(it)
    IN /\ Cardinality(items) < MaxItems
       /\ removedAt = 0 \/ w # "R"
       /\ fld = "o" => w = "R"
       /\ f <= MaxF
       /\ IF stale
          THEN \* Refused to its face: it pulls the group and seals again.
               /\ knows' = [knows EXCEPT ![w] = TRUE]
               /\ UNCHANGED <<items, recv, acc>>
          ELSE /\ items' = items \cup {it}
               /\ UNCHANGED knows
               /\ IF w \in Honest
                  THEN /\ recv' = [recv EXCEPT ![w] = @ \cup {id}]
                       /\ acc' = [acc EXCEPT ![w][fld] = id]
                  ELSE UNCHANGED <<recv, acc>>
       /\ UNCHANGED <<now, removedAt, frozenMax, frozenSet>>

\* After the removal, the holder of R's keys signs anything it likes.
Forge(fld, h, f) ==
    LET id == Cardinality(items) + 1 IN
    /\ removedAt # 0 /\ Cardinality(items) < MaxItems
    /\ (fld = "x") = (f = 0)
    /\ items' = items \cup {[id |-> id, w |-> "R", fld |-> fld, h |-> h, f |-> f,
                             e |-> 1, after |-> TRUE]}
    /\ UNCHANGED <<now, removedAt, frozenMax, frozenSet, knows, recv, acc>>

\* The removal version takes A's hybrid clock, past every stamp A has seen.
Remove ==
    LET seen == {Item(i).h : i \in recv["A"]}
        m == MaxStamp(seen)
    IN
    /\ removedAt = 0
    /\ removedAt' = IF m > now THEN m ELSE now
    /\ frozenMax' = MaxStamp({Item(i).h : i \in {j \in recv["A"] : Item(j).w = "R"}})
    /\ frozenSet' = {i \in recv["A"] : Item(i).w = "R"}
    /\ knows' = [knows EXCEPT !["A"] = TRUE]
    /\ UNCHANGED <<now, items, recv, acc>>

Learn(d) ==
    /\ removedAt # 0 /\ ~knows[d]
    /\ knows' = [knows EXCEPT ![d] = TRUE]
    /\ UNCHANGED <<now, items, removedAt, frozenMax, frozenSet, recv, acc>>

Deliver(d, i) ==
    /\ i \in Ids /\ i \notin recv[d]
    /\ Accept(d, i)
    /\ UNCHANGED <<now, items, removedAt, frozenMax, frozenSet, knows>>

Next ==
    \/ Tick \/ Remove
    \/ \E d \in Honest : Learn(d)
    \/ \E w \in Members, fld \in Fields : Write(w, fld)
    \/ \E fld \in Fields, h \in 1..MaxT, f \in 0..MaxF : Forge(fld, h, f)
    \/ \E d \in Honest, i \in 1..MaxItems : Deliver(d, i)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* A member that holds the removal version shows nothing R signed after it.
NoPostRemovalData ==
    \A d \in Honest : knows[d] =>
        \A fld \in Fields : Shown(d)[fld] # 0 => ~Item(Shown(d)[fld]).after

\* What R wrote while a member, and the remover held, stays valid afterwards.
ValidAtStamp ==
    \A d \in Honest, i \in frozenSet : i \in recv[d] => Valid(i, d)

\* An honest member's write that the relay stored is accepted by every member
\* that holds the removal version: never acknowledged and then dropped.
NoSilentEpochDrop ==
    \A it \in items, d \in Honest : (it.w \in Honest /\ knows[d]) => FreshEpoch(it)

\* Members that received the same items and the same group show the same.
Converge ==
    \A d, e \in Honest :
        (recv[d] = recv[e] /\ knows[d] = knows[e]) => Shown(d) = Shown(e)
=============================================================================
