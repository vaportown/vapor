----------------------------- MODULE ClockSkew -----------------------------
(*
 * Clocks that run ahead, the skew bound, and released clients side by side.
 *
 * Devices write one shared field and merge it last writer wins by hybrid
 * clock stamp. A device's persisted clock only rises: it moves past every stamp
 * the device adopts. In the legacy shape a client adopts every stamp it
 * receives, whatever its distance from the relay's time. A new
 * build may hold a change stamped more than `Bound` past the time the relay
 * received it, and adopt a remote stamp only up to `now + Bound`.
 *
 * `Mode` selects when a new build does that:
 *   "always"  holding and bounded adoption for every person;
 *   "flag"    only once the relay has turned the per-person flag on.
 * The relay turns the flag on only after a dry run shows no persisted clock
 * and no stored stamp ahead of its time. With `FlagNeedsAllNew`, it also waits
 * until no released client of the person is signed in. With the flag on, the
 * relay refuses a new build's change stamped past `now + Bound` to its face;
 * it accepts a released client's push, as the legacy shape specifies.
 *
 * Released clients in `Absent` are signed out at the start and may sign in at
 * any time, also after the flag is on. With `FlagOffOnSignIn` (the rule) the
 * relay turns the flag off before it accepts anything from a released client
 * that signs in; new builds then stop bounding and apply what they held.
 *
 * A new build learns the flag from the relay's deltas (`view`). With
 * `FlagFirst` (the rule) the relay puts a flag change at the head of every
 * new build's next delta, so the device applies it before anything after
 * it; the mutant lets a delta arrive before the flag change.
 *
 * On `clock_ahead` a new build lowers its persisted clock to the larger of
 * the relay's time and the highest stamp it holds that the relay accepted,
 * so its next write is stamped one past that (`Lower`, the rule; the mutant
 * keeps the clock, which only rises).
 *
 * A stamp is one integer counting `Steps` stamps per millisecond: its
 * millisecond is h \div Steps and the rest is the counter, which carries
 * into the next millisecond at its maximum. Times (the relay's clock, the
 * bound) are milliseconds.
 *
 * The adoption cap (`Cap`) is the millisecond past which a bounding device
 * holds a change, and to which it lowers a stamp it adopts:
 *   "rt"        the time the relay recorded for the change, plus the bound
 *               (the model's rule for a rule-following relay);
 *   "device"    the device's clock plus the bound;
 *   "relay"     max(device clock, min(relay time, device clock + Lead)) plus
 *               the bound (ruling 83 g);
 *   "uncapped"  max(device clock, relay time) plus the bound (a mutant).
 * With `Colluders`, the relay colludes with those devices: it stores their
 * write (see Collude) whatever the flag. The
 * devices' wall clocks are right, so the relay's clock is theirs.
 *
 * Abstracted away: the device part of a stamp (equal stamps break by device
 * number), more than one field, and the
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
    MaxWrites,         \* Writes in one behaviour
    Absent,            \* Released devices signed out at the start
    FlagOffOnSignIn,   \* A released sign-in turns the flag off
    FlagFirst,         \* A flag change heads the next delta
    Lower,             \* clock_ahead lowers the persisted clock
    Steps,             \* Stamps per millisecond (counter values)
    Tie,               \* Equal stamps: "device" number breaks the tie (the
                       \* rule), or the "incoming" write wins (a mutant)
    Cap,               \* The adoption cap: see CapMs
    Lead,              \* How far the relay's time may raise the cap (24 h)
    Colluders          \* New builds whose keys the thief holds, with a lying relay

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
    nextId,
    present,  \* Devices signed in
    offs,     \* TRUE once a sign-in has turned the flag off
    view,     \* [NewBuilds -> BOOLEAN] the flag as each new build applied it
    ahead,    \* [Devices -> Nat] clock_ahead answers since the last accepted write
    early     \* a new build took a released device's write before the flag's removal

vars == <<now, pc, flag, items, recv, held, win, jumped, answers, nextId, present, offs,
          view, ahead, early>>

Max(a, b) == IF a >= b THEN a ELSE b
U(ms) == ms * Steps                 \* the first stamp of a millisecond
Top(ms) == ms * Steps + Steps - 1   \* the last stamp of a millisecond
MsOf(h) == h \div Steps
Min(a, b) == IF a <= b THEN a ELSE b
Item(i) == CHOOSE it \in items : it.id = i
Ids == {it.id : it \in items}

CapMs(i) ==
    CASE Cap = "rt" -> Item(i).rt + Bound
      [] Cap = "device" -> now + Bound
      [] Cap = "relay" -> Max(now, Min(Item(i).rt, now + Lead)) + Bound
      [] OTHER -> Max(now, Item(i).rt) + Bound

\* Does this device hold and bound adoption at this point?
Bounded(d) == d \in NewBuilds /\ (Mode = "always" \/ view[d])

Beats(a, b) == \/ b = 0
               \/ Item(a).h > Item(b).h
               \/ (Item(a).h = Item(b).h /\ (Tie = "incoming" \/ Item(a).w > Item(b).w))

\* The largest stamp a device has received, applied or held.
SeenMax(d) == LET S == {Item(i).h : i \in recv[d]}
              IN IF S = {} THEN 0 ELSE CHOOSE m \in S : \A x \in S : x <= m

\* The largest stamp a device has applied (received and not held).
SeenApplied(d) == LET S == {Item(i).h : i \in recv[d] \ held[d]}
                  IN IF S = {} THEN 0 ELSE CHOOSE m \in S : \A x \in S : x <= m

\* The largest stamp a device wrote itself.
OwnMax(d) == LET S == {it.h : it \in {it \in items : it.w = d}}
             IN IF S = {} THEN 0 ELSE CHOOSE m \in S : \A x \in S : x <= m

Init ==
    /\ now = 0
    /\ pc = [d \in Devices |-> IF d \in AheadAtStart THEN U(Far) ELSE 0]
    /\ flag = FALSE
    /\ items = {}
    /\ recv = [d \in Devices |-> {}]
    /\ held = [d \in Devices |-> {}]
    /\ win = [d \in Devices |-> 0]
    /\ jumped = {}
    /\ answers = {}
    /\ nextId = 1
    /\ present = Devices \ Absent
    /\ offs = FALSE
    /\ view = [d \in NewBuilds |-> FALSE]
    /\ ahead = [d \in Devices |-> 0]
    /\ early = FALSE

Tick ==
    /\ now < MaxNow
    /\ now' = now + 1
    /\ UNCHANGED <<pc, flag, items, recv, held, win, jumped, answers, nextId, present, offs,
                   view, ahead, early>>

\* A device writes the field. The relay refuses a new build's stamp past the
\* bound only with the flag on, and tells the device; a released push is
\* accepted, as the legacy shape specifies.
WriteIn(d) ==
    LET h == Max(U(now), pc[d]) + 1
        refused == d \in NewBuilds /\ flag /\ MsOf(h) > now + Bound
        it == [id |-> nextId, w |-> d, h |-> h, rt |-> now, seen |-> SeenMax(d),
               seenA |-> SeenApplied(d)]
    IN /\ nextId <= MaxWrites
       /\ nextId' = nextId + 1
       \* Refused: the clock goes back to the larger of the relay's time and
       \* the highest accepted stamp the device holds.
       /\ pc' = [pc EXCEPT ![d] =
                    IF refused /\ Lower THEN Max(U(now), SeenMax(d)) ELSE h]
       /\ ahead' = [ahead EXCEPT ![d] = IF refused THEN @ + 1 ELSE 0]
       /\ answers' = answers \cup {<<d, IF refused THEN "clock_ahead" ELSE "ok">>}
       /\ IF refused
          THEN UNCHANGED <<items, recv, win>>
          ELSE /\ items' = items \cup {it}
               /\ recv' = [recv EXCEPT ![d] = @ \cup {it.id}]
               /\ win' = [win EXCEPT ![d] = it.id]
       /\ UNCHANGED <<now, flag, held, jumped, present, offs, view, early>>

Write(d) ==
    /\ d \in present
    /\ WriteIn(d)

Apply(d, i) ==
    /\ win' = [win EXCEPT ![d] = IF Beats(i, win[d]) THEN i ELSE win[d]]
    /\ pc' = [pc EXCEPT ![d] =
                 Max(@, IF Bounded(d)
                        THEN Min(Item(i).h, Top(IF Cap = "rt" THEN now + Bound ELSE CapMs(i)))
                        ELSE Item(i).h)]

\* With FlagFirst a new build applies the flag as the relay has it before
\* the item; otherwise it keeps the view it last applied.
ViewAt(d) == IF FlagFirst THEN flag ELSE view[d]
BoundedAt(d) == d \in NewBuilds /\ (Mode = "always" \/ ViewAt(d))

ApplyAt(d, i) ==
    /\ win' = [win EXCEPT ![d] = IF Beats(i, win[d]) THEN i ELSE win[d]]
    /\ pc' = [pc EXCEPT ![d] =
                 Max(@, IF BoundedAt(d)
                        THEN Min(Item(i).h, Top(IF Cap = "rt" THEN now + Bound ELSE CapMs(i)))
                        ELSE Item(i).h)]

Deliver(d, i) ==
    /\ d \in present /\ i \in Ids /\ i \notin recv[d]
    /\ recv' = [recv EXCEPT ![d] = @ \cup {i}]
    /\ view' = IF d \in NewBuilds THEN [view EXCEPT ![d] = ViewAt(d)] ELSE view
    /\ early' = (early \/ (d \in NewBuilds /\ Item(i).w \in Released
                          /\ ViewAt(d) /\ ~flag))
    /\ IF BoundedAt(d) /\ MsOf(Item(i).h) > CapMs(i)
       THEN /\ held' = [held EXCEPT ![d] = @ \cup {i}]
            /\ UNCHANGED <<win, pc>>
       ELSE /\ ApplyAt(d, i)
            /\ UNCHANGED held
    /\ UNCHANGED <<now, flag, items, jumped, answers, nextId, present, offs, ahead>>

\* A new build applies the flag change from its next delta.
Learn(d) ==
    /\ d \in NewBuilds /\ view[d] # flag
    /\ view' = [view EXCEPT ![d] = flag]
    /\ UNCHANGED <<now, pc, flag, items, recv, held, win, jumped, answers, nextId,
                   present, offs, ahead, early>>

\* A held change is applied once the relay's clock reaches its stamp less the
\* bound, or as soon as the device stops bounding (flag off).
Unhold(d, i) ==
    /\ i \in held[d]
    /\ (MsOf(Item(i).h) <= (IF Cap = "rt" THEN now + Bound ELSE CapMs(i)) \/ ~Bounded(d))
    /\ held' = [held EXCEPT ![d] = @ \ {i}]
    /\ Apply(d, i)
    /\ UNCHANGED <<now, flag, items, recv, jumped, answers, nextId, present, offs,
                   view, ahead, early>>

EnableFlag ==
    /\ Mode = "flag" /\ ~flag
    \* The dry run reaches only the clocks of devices that are signed in.
    /\ \A d \in present : pc[d] <= Top(now + Bound)
    /\ \A it \in items : MsOf(it.h) <= it.rt + Bound
    /\ FlagNeedsAllNew => Released \cap present = {}
    /\ flag' = TRUE
    /\ UNCHANGED <<now, pc, items, recv, held, win, jumped, answers, nextId, present, offs,
                   view, ahead, early>>

\* A released client signs in. The relay sees its build before it accepts
\* anything from it.
SignIn(d) ==
    /\ d \in Absent \ present
    /\ present' = present \cup {d}
    /\ IF FlagOffOnSignIn /\ flag
       THEN flag' = FALSE /\ offs' = TRUE
       ELSE UNCHANGED <<flag, offs>>
    /\ UNCHANGED <<now, pc, items, recv, held, win, jumped, answers, nextId,
                   view, ahead, early>>

\* A colluding device writes; the lying relay stores it with a relay time
\* of its clock or of Far. The stamps: the last millisecond the cap allows
\* (past the device's own clock plus the bound when Lead > 0), the one after
\* it, and Far. Other stamps fall in one of these classes for every cap.
Collude(d) ==
    /\ d \in Colluders /\ d \in present /\ nextId <= MaxWrites
    /\ nextId' = nextId + 1
    /\ \E m \in {now + Lead + Bound, now + Lead + Bound + 1, Far}, r \in {now, Far} :
          items' = items \cup {[id |-> nextId, w |-> d, h |-> U(m), rt |-> r,
                                 seen |-> SeenMax(d), seenA |-> SeenApplied(d)]}
    /\ recv' = [recv EXCEPT ![d] = @ \cup {nextId}]
    /\ win' = [win EXCEPT ![d] = nextId]
    /\ UNCHANGED <<now, pc, flag, held, jumped, answers, present, offs, view, ahead, early>>

Jump(d) ==
    /\ d \notin jumped /\ pc[d] < U(Far)
    /\ jumped' = jumped \cup {d}
    /\ pc' = [pc EXCEPT ![d] = U(Far)]
    /\ ahead' = [ahead EXCEPT ![d] = 0]
    /\ UNCHANGED <<now, flag, items, recv, held, win, answers, nextId, present, offs,
                   view, early>>

Next ==
    \/ Tick \/ EnableFlag
    \/ \E d \in Devices : Write(d) \/ Jump(d) \/ SignIn(d) \/ Learn(d) \/ Collude(d)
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
    \A it \in items : it.w \notin Colluders => it.h > it.seen

\* Ruling 85 (a), a sanity check: an edit beats every value its device had
\* applied (a held change not counted). It holds under every cap, the
\* uncapped mutant included, so it is not evidence for the cap.
LaterEditWinsApplied ==
    \A it \in items : it.w \notin Colluders => it.h > it.seenA

\* Ruling 85 (b), the cap's guarantee: no honest device whose own clock did
\* not jump shows a value another device wrote stamped past its clock plus
\* the lead plus the bound, and no adoption moves its clock past that (its
\* own writes step one stamp past its clock, as always).
CapBounded ==
    \A d \in NewBuilds \ (Colluders \cup jumped) :
        /\ win[d] # 0 /\ Item(win[d]).w # d => MsOf(Item(win[d]).h) <= now + Lead + Bound
        /\ pc[d] <= Max(Top(now + Lead + Bound), OwnMax(d))

\* When a released device returns, no new build takes a write it pushes
\* before applying the flag's removal.
FlagOffFirst == ~early

\* A new build whose clock jumped has its next write accepted after one
\* clock_ahead answer. With one stamp per millisecond (Steps = 1, every
\* counter at its maximum) it fails at the bound's edge: see ClockSkewEdge.
ClockRecovers == \A d \in NewBuilds \cap jumped : ahead[d] <= 1

\* Witnesses, expected to fail in the passing configurations.
NeverFlagOn == ~flag
NeverFlagTurnedOff == ~offs
=============================================================================
