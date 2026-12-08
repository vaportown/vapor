----------------------------- MODULE ClockSkew -----------------------------
(*
 * Clocks that run ahead, the skew bound, and released clients side by side.
 *
 * Devices write one shared field and merge it last writer wins by hybrid
 * clock stamp. A device's persisted clock only rises: it moves past every stamp
 * the device adopts. A released client adopts any stamp it receives. A new
 * build may hold a change stamped more than `Bound` past the time the relay
 * received it, and adopt a remote stamp only up to `now + Bound`.
 *
 * `Mode` selects when a new build does that:
 *   "always"  holding and bounded adoption for every person;
 *   "flag"    only once the relay has turned the per-person flag on.
 * The relay turns the flag on only after a dry run shows no persisted clock
 * and no stored stamp ahead of its time. With `FlagNeedsAllNew`, it also waits
 * until no released client of the person remains. With the flag on, the relay
 * refuses a new build's change stamped past `now + Bound` to its face; it
 * accepts a released client's push as it always has.
 *
 * Abstracted away: the counter and device parts of a stamp (a stamp is one
 * integer; equal stamps break by device number), more than one field, and the
 * repair stamp (ClockRepair.tla). A wrong wall clock is a jump of a persisted
 * clock to `Far`, which is what the persisted clock keeps afterwards.
 *)
EXTENDS Integers, FiniteSets

CONSTANTS
    Released,          \* Devices on a released build (integers)
    NewBuilds,         \* Devices on a new build (integers)
    AheadAtStart,      \* Devices whose persisted clock is already at `Far`
    Mode,              \* "always" or "flag"
    FlagNeedsAllNew,   \* The relay also waits for every client to be new
    Bound,             \* The skew bound
    Far,               \* A stamp far ahead of any time in the model
    MaxNow,            \* Last tick of the relay's clock
    MaxWrites          \* Writes in one behaviour

Devices == Released \cup NewBuilds

VARIABLES
    now,      \* The relay's clock; device wall clocks are right
    pc,       \* [Devices -> Nat] persisted clock
    flag,     \* The per-person flag the relay announces
    items,    \* Writes the relay stored: [id, w, h, rt, seen]
    recv,     \* [Devices -> SUBSET ids] received, applied or held
    held,     \* [Devices -> SUBSET ids]
    win,      \* [Devices -> id or 0] the value each device shows
    jumped,   \* Devices whose clock has jumped
    answers,  \* Relay answers to pushes: <<device, answer>>
    nextId

vars == <<now, pc, flag, items, recv, held, win, jumped, answers, nextId>>

Max(a, b) == IF a >= b THEN a ELSE b
Min(a, b) == IF a <= b THEN a ELSE b
Item(i) == CHOOSE it \in items : it.id = i
Ids == {it.id : it \in items}

\* Does this device hold and bound adoption at this point?
Bounded(d) == d \in NewBuilds /\ (Mode = "always" \/ flag)

Beats(a, b) == \/ b = 0
               \/ Item(a).h > Item(b).h
               \/ (Item(a).h = Item(b).h /\ Item(a).w > Item(b).w)

\* The largest stamp a device has received, applied or held.
SeenMax(d) == LET S == {Item(i).h : i \in recv[d]}
              IN IF S = {} THEN 0 ELSE CHOOSE m \in S : \A x \in S : x <= m

Init ==
    /\ now = 0
    /\ pc = [d \in Devices |-> IF d \in AheadAtStart THEN Far ELSE 0]
    /\ flag = FALSE
    /\ items = {}
    /\ recv = [d \in Devices |-> {}]
    /\ held = [d \in Devices |-> {}]
    /\ win = [d \in Devices |-> 0]
    /\ jumped = {}
    /\ answers = {}
    /\ nextId = 1

Tick ==
    /\ now < MaxNow
    /\ now' = now + 1
    /\ UNCHANGED <<pc, flag, items, recv, held, win, jumped, answers, nextId>>

\* A device writes the field. The relay refuses a new build's stamp past the
\* bound only with the flag on, and tells the device; a released push is
\* accepted as today.
Write(d) ==
    LET h == Max(now, pc[d]) + 1
        refused == d \in NewBuilds /\ flag /\ h > now + Bound
        it == [id |-> nextId, w |-> d, h |-> h, rt |-> now, seen |-> SeenMax(d)]
    IN /\ nextId <= MaxWrites
       /\ nextId' = nextId + 1
       /\ pc' = [pc EXCEPT ![d] = h]
       /\ answers' = answers \cup {<<d, IF refused THEN "clock_ahead" ELSE "ok">>}
       /\ IF refused
          THEN UNCHANGED <<items, recv, win>>
          ELSE /\ items' = items \cup {it}
               /\ recv' = [recv EXCEPT ![d] = @ \cup {it.id}]
               /\ win' = [win EXCEPT ![d] = it.id]
       /\ UNCHANGED <<now, flag, held, jumped>>

Apply(d, i) ==
    /\ win' = [win EXCEPT ![d] = IF Beats(i, win[d]) THEN i ELSE win[d]]
    /\ pc' = [pc EXCEPT ![d] =
                 Max(@, IF Bounded(d) THEN Min(Item(i).h, now + Bound) ELSE Item(i).h)]

Deliver(d, i) ==
    /\ i \in Ids /\ i \notin recv[d]
    /\ recv' = [recv EXCEPT ![d] = @ \cup {i}]
    /\ IF Bounded(d) /\ Item(i).h > Item(i).rt + Bound
       THEN /\ held' = [held EXCEPT ![d] = @ \cup {i}]
            /\ UNCHANGED <<win, pc>>
       ELSE /\ Apply(d, i)
            /\ UNCHANGED held
    /\ UNCHANGED <<now, flag, items, jumped, answers, nextId>>

\* A held change is applied once the relay's clock reaches its stamp less the
\* bound, or as soon as the device stops bounding (flag off).
Unhold(d, i) ==
    /\ i \in held[d]
    /\ (Item(i).h <= now + Bound \/ ~Bounded(d))
    /\ held' = [held EXCEPT ![d] = @ \ {i}]
    /\ Apply(d, i)
    /\ UNCHANGED <<now, flag, items, recv, jumped, answers, nextId>>

EnableFlag ==
    /\ Mode = "flag" /\ ~flag
    /\ \A d \in Devices : pc[d] <= now + Bound
    /\ \A it \in items : it.h <= it.rt + Bound
    /\ FlagNeedsAllNew => Released = {}
    /\ flag' = TRUE
    /\ UNCHANGED <<now, pc, items, recv, held, win, jumped, answers, nextId>>

Jump(d) ==
    /\ d \notin jumped /\ pc[d] < Far
    /\ jumped' = jumped \cup {d}
    /\ pc' = [pc EXCEPT ![d] = Far]
    /\ UNCHANGED <<now, flag, items, recv, held, win, answers, nextId>>

Next ==
    \/ Tick \/ EnableFlag
    \/ \E d \in Devices : Write(d) \/ Jump(d)
    \/ \E d \in Devices, i \in 1..MaxWrites : Deliver(d, i) \/ Unhold(d, i)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
TypeOK ==
    /\ now \in 0..MaxNow
    /\ \A d \in Devices : held[d] \subseteq recv[d] /\ win[d] \in Ids \cup {0}

\* Devices that received the same changes and hold none back show one value.
Converge ==
    \A d, e \in Devices :
        (recv[d] = recv[e] /\ held[d] = {} /\ held[e] = {}) => win[d] = win[e]

\* An edit made after its device received a value beats that value, so a
\* person's later edit is never dropped in favour of an earlier one.
LaterEditWins ==
    \A it \in items : it.h > it.seen

\* A released client's push gets today's answer: accepted. The per-op
\* clock_ahead result goes only to new builds, which re-stamp on it.
ReleasedPushUnchanged ==
    \A a \in answers : a[1] \in Released => a[2] = "ok"
=============================================================================
