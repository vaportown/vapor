------------------------------ MODULE Removal ------------------------------
(*
 * What a removed device's items are worth after its removal: the freeze of
 * its item chain, and re-judging over what members keep.
 *
 * Members A and B write; R is the device A removes. R's owner writes
 * honestly, before and after the removal (offline work delivered late), and
 * a thief holds R's key from the start, so it can sign items at any position
 * of R's chain at any time, before the removal as well as after. Each item R
 * signs carries its counter `n` (one more than the item it follows) and
 * `prev`, the id of that item, standing for its hash, so R's items form a
 * chain. The relay keeps R's list of items and, with `ForkCheck`, refuses a
 * second item at a counter it already holds (equivocation). With
 * `LinkCheck` it also refuses an item whose `prev` is not the item its list
 * holds at the counter before. With `DeviceLink` every member makes the same
 * check against the items of R it has accepted: an item whose `prev` is not
 * the accepted item at the counter before, or that is not the `prev` of the
 * accepted item at the counter after, is not accepted, and the member shows
 * the fork.
 *
 * Fields, any subset of three: "x" is a shared field (last writer wins by
 * stamp), "o" is an owned row of R's host (higher fence first, then stamp),
 * and "s" is the derived-text setting (generation first).
 *
 * The removal. A fetches R's list from the relay, which serves as much of it
 * as it likes (`served`, not atomic with the signing). With `Ask` it asks B,
 * if B is online, for the items of R that B verified, and waits a bounded
 * time. It then freezes the newest head that descends from every item of R it
 * holds and every item B reported; when no single head does, R's chain has
 * forked, A shows it, and takes the head whose chain holds the most of those
 * items, then the lower counter. With `Descend` = FALSE (a mutant) it takes
 * the newest item it holds instead. With `Wait` (a mutant) it signs only
 * once the relay has served the whole list and B has answered.
 *
 * `Rule` selects how a member holding the removal judges R's items:
 *   "chain"       an item is valid when it is on the chain ending at the
 *                 frozen head;
 *   "counter"     a mutant without the previous-item link: valid when its
 *                 counter is at or below the frozen head's;
 *   "at_stamp"    valid when stamped before the removal plus the bound;
 *   "freeze_max"  also at or below the highest stamp of R the remover held.
 *
 * Each member keeps, per field, its winner, and for `Keep` time steps every
 * item it replaced or that lost or was refused on arrival (`KeepRule` =
 * "all", the rule), or only the items another device's item replaced
 * ("replaced", the first rule). A member that holds the removal version but
 * has not yet re-judged drops nothing. When it applies the removal it judges
 * its winners again and recomputes a refused one from what it keeps, and it
 * re-sends its own latest write of that field to the other member. With
 * `AskMembers` = "refused", a member that refuses a winner asks the other
 * member, by sealed request, for its current winner of that field; with
 * "empty" (the rule as first worded) it asks only when it finds no valid
 * kept item; with "no" it never asks. A member answers with its winner once
 * that winner is valid after the removal; the asker verifies it and takes it
 * if it beats what it has; that answer is one exchange, not final. With
 * `Compare` (the rule), each member that applied the removal carries a digest
 * of its winners in presence while its window is open (abstract here: open
 * from applying, never closed in the model's bounded time), and on a
 * mismatch the pair sends each other its winners, which each verifies and
 * takes if better, until the digests match. Without it (a mutant: the one-time
 * answer of round five) nothing repairs a winner after the answer. With `Liar` the relay may deliver any item anyone signed, forks
 * included, to any member; without it, it delivers what it accepted, in any
 * order, or withholds it.
 *)
EXTENDS Integers, FiniteSets

CONSTANTS Rule, Liar, Ask, Descend, Wait, Stall, Thief, ForkCheck, LinkCheck, DeviceLink,
          EpochStale,
          Store, Keep, KeepRule, AskMembers, Compare, DropKept,
          Fields, Writers, Bound, MaxT, MaxF, MaxItems

Honest == {"A", "B"}

VARIABLES
    now,
    items,       \* [id, w, fld, h, f, e, n, prev, forged, late]
    rl,          \* ids of R's items the relay accepted into R's list
    removedAt,   \* stamp of the removal version, 0 before it
    frozenHead,  \* id of the frozen head, 0 if none
    frozenMax,   \* highest stamp of R that A held (for "freeze_max")
    reported,    \* R's items A held, and B's if B was online, when A signed
    got,         \* [Honest -> BOOLEAN] holds the removal version
    knows,       \* [Honest -> BOOLEAN] applied it and re-judged
    rok,         \* [Honest -> SUBSET ids] items of R the member accepted
    recv,        \* [Honest -> SUBSET ids] every item received
    win,         \* [Honest -> [Fields -> id or 0]] the winner kept
    sup,         \* [Honest -> SUBSET <<id, time replaced>>] kept replaced items
    resend,      \* <<member, id>> re-sent items not yet delivered
    forkShown,   \* [Honest -> BOOLEAN] shows "signed two different histories"
    asks,        \* <<member, field>> requests for the other member's winner
    wnd          \* each member's comparison set for the removal: "open" or "gone"

vars == <<now, items, rl, removedAt, frozenHead, frozenMax,
          reported, got, knows, rok, recv, win, sup, resend, forkShown, asks, wnd>>

Ids == {it.id : it \in items}
Item(i) == CHOOSE it \in items : it.id = i
RIds == {i \in Ids : Item(i).w = "R"}

\* Fence, then stamp, then the id (standing for the counter and device).
Key(it) == <<it.f, it.h, it.id>>
Gt(a, b) == \/ a[1] > b[1]
            \/ a[1] = b[1] /\ a[2] > b[2]
            \/ a[1] = b[1] /\ a[2] = b[2] /\ a[3] > b[3]
Beats(i, j) == j = 0 \/ Gt(Key(Item(i)), Key(Item(j)))

Max(S) == IF S = {} THEN 0 ELSE CHOOSE m \in S : \A x \in S : x <= m

\* An old-epoch item stamped after the removal plus the bound is refused.
FreshEpoch(it) == ~(it.e = 1 /\ removedAt # 0 /\ it.h > removedAt + Bound)

\* R's items on the chain that ends at item h, following each `prev`.
RECURSIVE Chain(_)
Chain(h) == IF h = 0 \/ h \notin Ids THEN {} ELSE {h} \cup Chain(Item(h).prev)

\* Whether item i is valid at a member that holds the removal (k) or not.
ValidK(i, k) ==
    LET it == Item(i) IN
    IF it.w # "R" THEN k => FreshEpoch(it)
    ELSE \/ ~k
         \/ Rule = "chain" /\ i \in Chain(frozenHead)
         \/ Rule = "counter" /\ frozenHead # 0 /\ it.n <= Item(frozenHead).n
         \/ Rule = "at_stamp" /\ it.h < removedAt + Bound
         \/ Rule = "freeze_max" /\ it.h < removedAt + Bound /\ it.h <= frozenMax

Valid(i, d) == ValidK(i, knows[d])

\* The best item among S for a field, valid at member d holding the removal.
Best(d, S, fld) ==
    LET T == {i \in S : Item(i).fld = fld /\ ValidK(i, TRUE)
                        /\ (Item(i).w = "R" => i \in rok[d])}
    IN IF T = {} THEN 0 ELSE CHOOSE i \in T : \A j \in T : i = j \/ Beats(i, j)

\* What a member re-judges from: with Store = "kept", its winners and what
\* it kept; with "received" (a bound on the state space for the freeze
\* configurations), everything it received.
Kept(d) == IF Store = "kept" THEN {p[1] : p \in sup[d]} ELSE recv[d]

\* Receiving an item: it replaces the winner when it is valid and beats it;
\* the replaced item is kept when the new one is another device's.
Take(d, i, ok) ==
    LET fld == Item(i).fld
        old == win[d][fld]
        takes == ok /\ Valid(i, d) /\ Beats(i, old)
    IN /\ win' = [win EXCEPT ![d][fld] = IF takes THEN i ELSE @]
       /\ sup' = IF Store # "kept" THEN sup ELSE [sup EXCEPT ![d] =
                    CASE takes /\ old # 0
                           /\ (KeepRule = "all" \/ Item(old).w # Item(i).w)
                           -> @ \cup {<<old, now>>}
                      [] ~takes /\ KeepRule = "all" -> @ \cup {<<i, now>>}
                      [] OTHER -> @]

\* A second item of R at a counter it already holds.
Forks(S) == \E i, j \in S \cap RIds : i # j /\ Item(i).n = Item(j).n

\* The member's link check: i conflicts with an accepted item of R at the
\* counter before or after it.
Unlinked(d, i) ==
    \E j \in rok[d] :
        \/ Item(j).n = Item(i).n - 1 /\ Item(i).prev # j
        \/ Item(j).n = Item(i).n + 1 /\ Item(j).prev # i

Receive(d, i) ==
    LET isR == Item(i).w = "R"
        bad == isR /\ DeviceLink /\ Unlinked(d, i)
    IN
    /\ recv' = [recv EXCEPT ![d] = @ \cup {i}]
    /\ rok' = [rok EXCEPT ![d] = IF isR /\ ~bad THEN @ \cup {i} ELSE @]
    /\ forkShown' = [forkShown EXCEPT ![d] = @ \/ Forks(recv'[d]) \/ bad]
    /\ Take(d, i, ~bad)

\* Applying the removal: refused winners are recomputed from what the member
\* keeps and its own writes (which it never drops), and its own latest write
\* of each such field is re-sent.
Rejudge(d) ==
    LET refusedF == {fld \in Fields : win[d][fld] # 0 /\ ~ValidK(win[d][fld], TRUE)}
        mine(fld) == {i \in recv[d] : Item(i).w = d /\ Item(i).fld = fld}
        latest(fld) == CHOOSE i \in mine(fld) : \A j \in mine(fld) : j <= i
    IN /\ win' = [win EXCEPT ![d] = [fld \in Fields |->
                     IF fld \in refusedF THEN Best(d, Kept(d) \cup mine(fld), fld)
                     ELSE @[fld]]]
       /\ resend' = resend \cup {<<e, latest(fld)>> :
                        e \in Honest \ {d},
                        fld \in {g \in refusedF : mine(g) # {}}}
       /\ asks' = CASE AskMembers = "refused" -> asks \cup {<<d, fld>> : fld \in refusedF}
                     [] AskMembers = "empty" ->
                          asks \cup {<<d, fld>> : fld \in {g \in refusedF :
                                                      Best(d, Kept(d) \cup mine(g), g) = 0}}
                     [] OTHER -> asks

Init ==
    /\ now = 1 /\ items = {} /\ rl = {}
    /\ removedAt = 0 /\ frozenHead = 0 /\ frozenMax = 0 /\ reported = {}
    /\ got = [d \in Honest |-> FALSE]
    /\ knows = [d \in Honest |-> FALSE]
    /\ rok = [d \in Honest |-> {}]
    /\ recv = [d \in Honest |-> {}]
    /\ win = [d \in Honest |-> [fld \in Fields |-> 0]]
    /\ sup = [d \in Honest |-> {}]
    /\ resend = {}
    /\ forkShown = [d \in Honest |-> FALSE]
    /\ asks = {}
    /\ wnd = [d \in Honest |-> "open"]

\* Time passes; kept items older than `Keep` are dropped, except at a member
\* that holds the removal version and has not yet re-judged.
Tick ==
    /\ now < MaxT
    /\ now' = now + 1
    /\ sup' = [d \in Honest |->
                IF got[d] /\ ~knows[d] THEN sup[d]
                ELSE {p \in sup[d] : p[2] + Keep >= now'}]
    /\ UNCHANGED <<wnd, items, rl, removedAt, frozenHead, frozenMax,
                   reported, got, knows, rok, recv, win, resend, forkShown, asks>>

Fence(fld) == IF fld = "x" THEN 0
              ELSE Max({it.f : it \in {x \in items : x.fld = fld}}) + 1

\* The relay accepts R's item into R's list unless it holds that counter
\* (`ForkCheck`) or, with `LinkCheck`, the item's `prev` is not the item the
\* list holds at the counter before.
Linked(it) == IF it.prev = 0 THEN it.n = 1 ELSE it.prev \in rl
ToList(it) ==
    IF /\ it.w = "R"
       /\ ~(ForkCheck /\ \E j \in rl : Item(j).n = it.n)
       /\ (LinkCheck => Linked(it))
    THEN rl' = rl \cup {it.id} ELSE UNCHANGED rl

\* A device writes honestly at its clock, which never falls behind a stamp
\* it received. R's owner extends R's own chain.
Write(w, fld) ==
    LET id == Cardinality(items) + 1
        f == Fence(fld)
        \* Bounded adoption (2.1): a clock takes a received stamp only
        \* within the skew bound of its own time.
        seen == {Item(i).h : i \in IF w \in Honest THEN recv[w] ELSE {}}
        h == Max({t \in seen : t <= now + Bound} \cup {now})
        own == {x \in items : x.w = "R" /\ ~x.forged}
        last == IF own = {} THEN 0
                ELSE (CHOOSE x \in own : \A y \in own : y.n <= x.n).id
        n == IF w = "R" THEN (IF last = 0 THEN 1 ELSE Item(last).n + 1) ELSE 0
        mk(e) == [id |-> id, w |-> w, fld |-> fld, h |-> h, f |-> f, e |-> e,
                  n |-> n, prev |-> IF w = "R" THEN last ELSE 0,
                  forged |-> FALSE, late |-> removedAt # 0]
        it == mk(IF w \in Honest /\ knows[w] THEN 2 ELSE 1)
    IN /\ Cardinality(items) < MaxItems
       \* The relay, which holds the group, answers epoch_stale to the
       \* writer: nothing is stored, and the writer applies the removal
       \* (Apply) and seals the write again under the new epoch.
       /\ ~(EpochStale /\ w \in Honest /\ ~FreshEpoch(it))
       /\ fld = "o" => w = "R"
       /\ f <= MaxF
       /\ items' = items \cup {it}
       /\ ToList(it)
       \* The writer stores its own write when the relay confirms it
       \* (Deliver), like any other item.
       /\ UNCHANGED <<wnd, now, removedAt, frozenHead, frozenMax,
                      reported, resend, got, knows, rok, recv, win, sup, forkShown, asks>>

\* The thief signs with R's key at any position of R's chain, at any time.
Forge(fld, h, f, prev) ==
    LET id == Cardinality(items) + 1
        it == [id |-> id, w |-> "R", fld |-> fld, h |-> h, f |-> f, e |-> 1,
               n |-> IF prev = 0 THEN 1 ELSE Item(prev).n + 1, prev |-> prev,
               forged |-> TRUE, late |-> removedAt # 0]
    IN /\ Thief
       /\ Cardinality(items) < MaxItems
       /\ (fld = "x") = (f = 0)
       /\ prev = 0 \/ prev \in RIds
       /\ items' = items \cup {it}
       /\ ToList(it)
       /\ UNCHANGED <<wnd, now, removedAt, frozenHead, frozenMax,
                      reported, got, knows, rok, recv, win, sup, resend, forkShown, asks>>

\* The freeze and the removal, signed by A.
\* The relay serves A any prefix of R's list (any chain when it lies), and B
\* answers or not; with `Stall` the relay serves nothing and B never answers.
\* The fetch is not atomic with the signing: R's later items can reach
\* members before or after.
Remove ==
    \E c \in IF Liar THEN RIds \cup {0} ELSE {0},
      served \in IF Stall THEN {0} ELSE 0..MaxItems,
      online \in IF Stall THEN {FALSE} ELSE BOOLEAN :
    LET fetched == IF Liar THEN Chain(c)
                   ELSE {i \in rl : Item(i).n <= served}
        held == (recv["A"] \cap RIds) \cup fetched
        reports == IF Ask /\ online THEN recv["B"] \cap RIds ELSE {}
        need == held \cup reports
        heads == {h \in need : need \subseteq Chain(h)}
        tips == {h \in need : ~\E j \in need : j # h /\ h \in Chain(j)}
        score(h) == Cardinality(Chain(h) \cap need)
        forkHead == CHOOSE h \in tips :
                      \A j \in tips : \/ score(j) < score(h)
                                      \/ score(j) = score(h) /\ Item(h).n <= Item(j).n
        newest(S) == CHOOSE h \in S : \A j \in S : Item(j).n <= Item(h).n
        top == IF need = {} THEN 0
               ELSE IF ~Descend THEN newest(IF held # {} THEN held ELSE need)
               ELSE IF heads # {} THEN newest(heads)
               ELSE forkHead
        stamp == Max({t \in {Item(i).h : i \in recv["A"]} : t <= now + Bound}
                     \cup {now})
    IN
    /\ removedAt = 0
    /\ Wait => (/\ \A i \in rl : Item(i).n <= served
                /\ online)
    /\ removedAt' = stamp
    /\ frozenHead' = top
    /\ frozenMax' = Max({Item(i).h : i \in held})
    \* What members had verified when A signed: A's own, and B's if B was
    \* online, whether or not A asked.
    /\ reported' = held \cup (IF online THEN recv["B"] \cap RIds ELSE {})
    /\ forkShown' = [forkShown EXCEPT !["A"] = @ \/ (need # {} /\ heads = {})]
    \* A applies the version once the relay appended it (Apply below).
    /\ UNCHANGED <<wnd, now, items, rl, got, knows, rok, recv, win, sup,
                   resend, asks>>

\* After the removal: a member receives the version, then applies it and
\* re-judges.
GetRemoval(d) ==
    /\ removedAt # 0
    /\ ~got[d]
    /\ got' = [got EXCEPT ![d] = TRUE]
    /\ UNCHANGED <<wnd, now, items, rl, removedAt, frozenHead, frozenMax, reported,
                   knows, rok, recv, win, sup, resend, forkShown, asks>>

Apply(d) ==
    /\ got[d]
    /\ ~knows[d]
    /\ knows' = [knows EXCEPT ![d] = TRUE]
    /\ Rejudge(d)
    /\ UNCHANGED <<wnd, now, items, rl, removedAt, frozenHead,
                   frozenMax, reported, got, rok, recv, sup, forkShown>>

\* The relay delivers an item: what it accepted, or anything if it lies.
Deliver(d, i) ==
    /\ i \in Ids /\ i \notin recv[d]
    /\ Liar \/ i \in rl \/ Item(i).w # "R"
    /\ Receive(d, i)
    /\ UNCHANGED <<wnd, now, items, rl, removedAt, frozenHead,
                   frozenMax, reported, got, knows, resend, asks>>

\* A re-sent write arrives.
Resent(p) ==
    /\ p \in resend
    /\ resend' = resend \ {p}
    /\ Receive(p[1], p[2])
    /\ UNCHANGED <<wnd, now, items, rl, removedAt, frozenHead,
                   frozenMax, reported, got, knows, asks>>

\* Member e answers d's request with its current winner of the field when
\* that winner is valid after the removal; d verifies it (the link check
\* included) and takes it as it takes any item.
Answer(e, a) ==
    LET i == win[e][a[2]] IN
    /\ a \in asks /\ e # a[1]
    \* A member answers only with a winner valid after the removal; one with
    \* none has nothing to answer yet, and the request stays open.
    /\ i # 0 /\ ValidK(i, TRUE)
    \* A member's own writes are local to it at once; the model stores them
    \* when the relay confirms them, so a member answers once it holds its own.
    /\ \A it \in items : (it.w = e /\ it.fld = a[2]) => it.id \in recv[e]
    /\ asks' = asks \ {a}
    /\ Receive(a[1], i)
    /\ UNCHANGED <<wnd, now, items, rl, removedAt, frozenHead, frozenMax, reported,
                   got, knows, resend>>

\* The digest: the member's winners (the model's fields are all re-judged by
\* the removal, since R may write each).
Digest(d) == {<<fld, win[d][fld]>> : fld \in Fields}

\* A comparison step: d and e applied the removal and their digests differ;
\* d verifies e's winner of a field and takes it, and this changes d's winner.
\* Whether d would take item i as its winner: Take's test, with Receive's
\* link check.
Takes(d, i) ==
    /\ ~(Item(i).w = "R" /\ DeviceLink /\ Unlinked(d, i))
    /\ Valid(i, d) /\ Beats(i, win[d][Item(i).fld])

\* The fields on which a comparison step from e to d changes d's winner.
CompareFields(d, e) ==
    IF Compare /\ d # e /\ knows[d] /\ knows[e]
       /\ wnd[d] = "open" /\ wnd[e] = "open" /\ Digest(d) # Digest(e)
    THEN {fld \in Fields : win[e][fld] # 0 /\ win[e][fld] # win[d][fld]
                           /\ Takes(d, win[e][fld])}
    ELSE {}

CompareStep(d, e) ==
    /\ \E fld \in CompareFields(d, e) : Receive(d, win[e][fld])
    /\ UNCHANGED <<wnd, now, items, rl, removedAt, frozenHead, frozenMax, reported,
                   got, knows, resend, asks>>

\* With `DropKept`, a member that applied the removal drops its comparison
\* set: its window ended and the further period it keeps the set for ran
\* out. The model does not separate the window from the further period: in
\* both a differing digest from the other member reopens the comparison.
DropSet(d) ==
    /\ DropKept /\ knows[d] /\ wnd[d] = "open"
    /\ wnd' = [wnd EXCEPT ![d] = "gone"]
    /\ UNCHANGED <<now, items, rl, removedAt, frozenHead, frozenMax, reported,
                   got, knows, rok, recv, win, sup, resend, forkShown, asks>>

Next ==
    \/ Tick \/ Remove
    \/ \E d \in Honest : GetRemoval(d) \/ Apply(d)
    \/ \E w \in Writers, fld \in Fields : Write(w, fld)
    \/ \E fld \in Fields, h \in 1..MaxT, f \in 0..MaxF, prev \in 0..MaxItems :
           Forge(fld, h, f, prev)
    \/ \E d \in Honest, i \in 1..MaxItems : Deliver(d, i)
    \/ \E p \in resend : Resent(p)
    \/ \E e \in Honest, a \in asks : Answer(e, a)
    \/ \E d, e \in Honest : CompareStep(d, e)
    \/ \E d \in Honest : DropSet(d)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* A member holding the removal shows no item the thief signed with R's key
\* unless it is on the chain of an item that A held or B reported when A
\* signed (members had verified it), and none signed after the removal.
NoPostRemovalData ==
    \A d \in Honest : knows[d] => \A fld \in Fields :
        LET i == win[d][fld] IN
        i # 0 => ~(/\ Item(i).w = "R" /\ Item(i).forged
                   /\ (Item(i).late \/ ~\E j \in reported : i \in Chain(j)))

\* Every item of R that R's owner wrote and that A held, or B held while
\* online, when A signed (so B could answer within the wait), stays valid
\* at every member.
HonestRowsKept ==
    \A d \in Honest : \A i \in reported : ~Item(i).forged => Valid(i, d)

\* The remover can always sign: nothing the relay or R does holds it up.
RemovalNeverWaits == removedAt = 0 => ENABLED Remove

\* The relay's list never holds two items of R at one counter, and a member
\* holding two shows the fork.
EquivocationShown ==
    /\ ~\E i, j \in rl : i # j /\ Item(i).n = Item(j).n
    /\ \A d \in Honest : Forks(recv[d]) => forkShown[d]

\* Members that applied the removal, received the same items, and have no
\* re-sent write, request, or comparison step on the way (CompareFields is
\* exactly when a comparison step is enabled) show the same
\* fields. With `Compare`, a mismatch always leaves a step that changes a
\* winner, so this says the comparison never gets stuck; it ends because each
\* step replaces a winner by a better valid one (the order is total and the
\* items finite).
RejudgeConverges ==
    \A d, e \in Honest :
        (/\ knows[d] /\ knows[e] /\ recv[d] = recv[e]
         /\ ~\E p \in resend : p[1] \in {d, e}
         /\ ~\E a \in asks : a[1] \in {d, e}
         /\ CompareFields(d, e) = {} /\ CompareFields(e, d) = {})
        => win[d] = win[e]

\* A member's write is never stored and later refused: an old-epoch write
\* past the bound is refused to the writer's face and sealed again.
OldEpochToFace ==
    \A i \in Ids, d \in Honest :
        (Item(i).w \in Honest /\ knows[d]) => Valid(i, d)

\* No member holds as winner an item of R whose `prev` is not the item of R
\* it accepted at the counter before, and a member that received two items
\* of R that do not link shows the fork.
DeviceLinkCheck ==
    \A d \in Honest :
        /\ \A fld \in Fields :
             LET i == win[d][fld] IN
             (i # 0 /\ Item(i).w = "R") =>
                 ~\E j \in rok[d] : Item(j).n = Item(i).n - 1 /\ Item(i).prev # j
        /\ (\E i, j \in recv[d] \cap RIds :
               Item(j).n = Item(i).n - 1 /\ Item(i).prev # j) => forkShown[d]

\* Witnesses, expected to fail.
NeverForgedDelivered ==
    ~\E d \in Honest : knows[d] /\ \E i \in recv[d] : Item(i).forged
NeverRejudged ==
    ~\E d \in Honest : knows[d] /\ \E p \in sup[d] : TRUE
NeverForkShown == \A d \in Honest : ~forkShown[d]
=============================================================================
