----------------------------- MODULE GroupChain -----------------------------
(*
 * The device group as a chain of signed versions.
 *
 * Each version names one parent. A relay that follows its rules appends a
 * version only as the child of its current head (a conditional write), so a
 * version signed on an older head loses the race and is never appended. A
 * device keeps the head it last verified and accepts only a version that
 * extends it, signed by a member entitled at the parent, whose state is the
 * parent's state with the change applied. The one exception is a `refound`,
 * signed by the recovery key, which a device accepts at any head when its
 * count is higher than any it has accepted.
 *
 * Devices.
 *   R      a member whose keys a thief holds from the start (stolen, or
 *          removed but still holding its keys). In Scenario "R" it is the
 *          only genesis member; in Scenario "AR" the honest A is genesis and
 *          added R. Scenario "H" is "R" with a members-only change the
 *          thief proposed confirmed and held: KT is the current recovery
 *          key, the person's K0 the previous one, and every epoch is sealed
 *          to both until the person's re-founding with K0 (ruling 79). The
 *          thief, holding KT, re-founds too. Scenario "C" is "R" where the
 *          person can take R's approve capability away (ruling 119).
 *   P      an honest phone, added by R after genesis in every scenario.
 *   A      an honest genesis device (Scenario "AR" only).
 *   N      an honest device in the person's hand that was never a member: it
 *          can be added by a join, or named by a `refound` (via recovery).
 *   Puppets  devices the thief may add with R's keys and then holds.
 * The person holds the recovery key K0, and K1 once the person sets it with
 * an immediate `recovery_set`. The thief never holds a recovery key the
 * person set.
 *
 * Kinds modelled: add, remove (cascade and keep, new epoch), the immediate
 * recovery_set (a member with approves, co-signed by the current recovery
 * key; new epoch), refound (new epoch). The members-only recovery_set, which
 * waits, is modelled in GroupRecovery.tla. rotate, legacy_off, and
 * clock_repair are signed by `approves` like add and change nothing these
 * properties read, so they are left out. replace is an add after a join
 * plus marking the old id replaced; it is not modelled here (see
 * sync-models.md), and neither is caps revocation.
 *
 * The relay that follows its rules makes every check of a version that the
 * unencrypted record allows (signer, state, caps, which devices have boxes) and
 * appends nothing that fails one. It cannot open boxes: the thief may sign a
 * version whose box for one uncompromised device does not open (`bad`), which that
 * device refuses. A device served a version that extends its head and fails a
 * check keeps its head and shows the split.
 * The thief signs such a version only with `BadBox`, which the configurations
 * about it set. Which pairs of devices compared heads is tracked only with
 * `Compare`, which the configurations about OneChain set.
 *
 * A device that accepts a `refound` holds back every device it names that a
 * removal the device accepted had removed, unless the person saw that
 * removal when preparing the refound (it is on the chain the refound was made
 * from). It seals nothing, and posts no epoch key, while it holds a device
 * back, until the person answers on it.
 *
 * `Liar` = FALSE: the relay follows its rules. It appends at the head, serves
 * its chain in order, refuses a device without a bearer, and appends a
 * `refound` after any head when its count is higher than every count on the
 * chain. `Liar` = TRUE: the relay keeps every version anyone signed and may
 * deliver any of them to any device at any time, in any order, any number of
 * times (withhold, reorder, replay, and show different chains to different
 * devices). It cannot sign.
 *
 * `Mutant` changes one part of one rule (see sync-models.md):
 *   "replay"          a device accepts a refound whatever its count
 *   "replay_equal"    a device accepts a refound whose count equals one it has
 *                     accepted (">=" for ">")
 *   "sole_rset"       an immediate recovery_set needs one member's signature
 *                     and no recovery key's
 *   "two_signers"     the earlier rule: an immediate recovery_set needs two
 *                     distinct members, not the recovery key
 *   "no_hold"         a device accepting a refound holds nothing back
 *   "relay_no_checks" the relay appends at its head after checking only the
 *                     signer's key
 *   "apply_badbox"    a device applies a version whose box for it does not
 *                     open
 *   "bearer"          the relay accepts a refound only from a device that
 *                     holds a bearer
 *   "race"            the relay appends a refound only when it was made at
 *                     the head, like any other version
 *   "stale_refound"   a refound is made from the device's own head, without
 *                     fetching to the relay's head and showing what was
 *                     removed since
 *   "no_approves"     a device accepts a version from any active member, not
 *                     only one with approves
 *   "no_state_check"  a device accepts the members a version states without
 *                     recomputing them from the parent and the change
 *   "no_caps_check"   a device accepts granted caps the signer lacks
 *   "no_boxes_check"  a device accepts epoch boxes without comparing them
 *                     with the members
 *   "no_post"         named devices do not post the older epoch keys they
 *                     hold when they accept a refound
 *   "seal_on_sign"    a device seals under a new epoch when it signs the
 *                     version, before the relay appended it
 *   "gh_v_only"       a device compares a received head by number only, not
 *                     by hash
 *   "relay_any_parent"  the relay's conditional write is keyed on the parent
 *                     existing on its chain instead of on the head
 *   "post_regardless" a named device posts its older keys at a refound
 *                     even while it holds a device back (the earlier rule)
 *   "target_only_hold" a device holds back only a removal's target, not the
 *                     devices its cascade removed (the rule before ruling 77)
 *   "seal_while_held" a device seals while it holds a device back
 *   "keep_displaced"  the person's re-founding with the held previous key
 *                     keeps the displaced key as the held one (Scenario "H")
 *   "refound_from_seen" a re-founding is built from the state the person
 *                     saw, and no device compares it (Scenario "C")
 *   "no_stop_check"   a device showing the split still accepts plain versions
 *   "no_path"         a device does not verify, in order, the versions of a
 *                     re-founding's chain after its head (Scenario "H")
 *   "compare_seen"    built from the state the person saw, and compared with
 *                     that state instead of the device's newest

 *)
EXTENDS Integers, FiniteSets, Sequences

CONSTANTS Scenario, Liar, Puppets, Mutant, MaxV, BadBox, Compare

None == "none"
HonestDevs == IF Scenario \in {"R", "H", "C"} THEN {"P", "N"} ELSE {"A", "P", "N"}
ThiefDevs == {"R"} \cup Puppets
Devs == {"A", "P", "N"} \cup ThiefDevs
Caps == {"ap", "app"}
PersonKeys == {"K0", "K1"}

StartMem == IF Scenario \in {"R", "H", "C"} THEN {"R", "P"} ELSE {"A", "R", "P"}
StartBy == [d \in Devs |->
              CASE d = "A" /\ Scenario = "AR" -> "g"
                [] d = "R" -> IF Scenario \in {"R", "H", "C"} THEN "g" ELSE "A"
                [] d = "P" -> "R"
                [] OTHER -> None]
\* R is a command-line Mac: it lacks the app-keys cap, and so does P,
\* which R added. Only A holds it.
StartCaps == [d \in Devs |->
              IF d = "A" /\ Scenario = "AR" THEN Caps
              ELSE IF d \in StartMem THEN {"ap"} ELSE {}]
StartSt == [mem |-> StartMem, ever |-> StartMem, by |-> StartBy,
            caps |-> StartCaps, eid |-> 1,
            \* Scenario "H": a members-only change the thief proposed from R is
            \* confirmed and held: its key KT is current and the person's K0
            \* is the held previous key, and every epoch is sealed to both.
            rk |-> IF Scenario = "H" THEN "KT" ELSE "K0",
            prev |-> IF Scenario = "H" THEN "K0" ELSE None]

\* The recovery boxes of an epoch sealed at state st: the current key's
\* and, during a hold, the previous key's (ruling 62).
RecBoxes(st) == {"rec:" \o st.rk} \cup (IF st.prev # None THEN {"rec:" \o st.prev} ELSE {})

StartV == [v |-> 1, par |-> 0, cnt |-> 0, kind |-> "start", sg |-> None,
           co |-> None, tgt |-> None, keep |-> {}, gc |-> {}, st |-> StartSt,
           eid |-> 1, boxes |-> StartMem \cup RecBoxes(StartSt), path |-> {1},
           stale |-> FALSE, known |-> {}, carry |-> {}, seen |-> 0, bad |-> None]

VARIABLES
    pool,      \* every version anyone signed, by id (index)
    rhead,     \* the rule-following relay's head (Liar = FALSE)
    app,       \* ids the rule-following relay appended
    head,      \* each honest device's verified head
    acc,       \* the highest refound count each honest device accepted
    keys,      \* epoch keys each honest device holds
    stopped,   \* honest devices showing "different device lists"
    sealedE,   \* epochs some honest device sealed an item under
    pend,      \* the person's refound, fetched but not yet posted
    posted,    \* <<version, epoch, poster>>: an older key posted sealed under
               \* that version's epoch
    ghostPre,  \* <<refound, epoch, device>>: keys named devices held when accepting
    owe,       \* <<refound, epoch>>: keys each device holds back while it
               \* holds a device back, until the person answers there
    leaked,    \* a device posted a removed target a key made at or after
               \* the removal it accepted
    heldSealed, \* a device sealed an item while it held a device back
    hremv,     \* honest removal versions each honest device accepted
    refused,   \* a refound refused by a rule-following relay, not as stale
    rolled,    \* a device's head moved back
    replayed,  \* a refound at or below an accepted count changed a state
    missed,    \* an exchange between split devices left one applying
    hold,      \* devices each uncompromised device holds back after a refound
    answered,  \* removals whose target the person answered for, on each of them
    compared,  \* <<d, e>>: e received d's head since either moved
    granted,   \* a device accepted a re-founding giving a listed entry more
               \* capabilities than the newest state it held (ruling 119)
    stopMoved  \* a device showing the split accepted a version that is not a
               \* re-founding

vars == <<pool, rhead, app, head, acc, keys, stopped, sealedE, pend, posted,
          ghostPre, hremv, refused, rolled, replayed, missed, hold, answered,
          compared, owe, leaked, heldSealed, granted, stopMoved>>

Ids == 1..Len(pool)
V(i) == pool[i]
St(i) == pool[i].st
Path(i) == pool[i].path

Max(S) == IF S = {} THEN 0 ELSE CHOOSE m \in S : \A n \in S : n <= m
MaxCnt(i) == Max({pool[j].cnt : j \in Path(i)})

\* d's added_by chain reaches t without passing through the signer s.
RECURSIVE Leads(_, _, _, _, _)
Leads(st, d, t, s, n) ==
    LET a == st.by[d] IN
    /\ n > 0
    /\ a \in Devs
    /\ a # s
    /\ (a = t \/ Leads(st, a, t, s, n - 1))

Cascade(st, t, s) ==
    {d \in st.mem \ {t, s} : Leads(st, d, t, s, Cardinality(Devs))}

Approves(st, d) == d \in st.mem /\ "ap" \in st.caps[d]

\* The state a change produces from its parent's state.
Apply(st, k, s, t, keep, gc, id) ==
    CASE k = "add" ->
           [st EXCEPT !.mem = @ \cup {t}, !.ever = @ \cup {t},
                      !.by[t] = s, !.caps[t] = gc]
      [] k = "remove" ->
           [st EXCEPT !.mem = @ \ ({t} \cup (Cascade(st, t, s) \ keep)),
                      !.eid = id]
      [] k = "rset" -> [st EXCEPT !.rk = t, !.eid = id]
      \* Scenario "C": a member takes the approve capability from another.
      [] k = "drop" -> [st EXCEPT !.caps[t] = @ \ {"ap"}]
      [] OTHER -> st

NewEpoch(k) == k \in {"remove", "rset", "refound"}

\* ------------------------------------------------------------------------
\* What a device checks of a version, given the state it extends.

SignerOK(x, pst) ==
    CASE x.kind = "refound" -> x.sg = pst.rk \/ (pst.prev # None /\ x.sg = pst.prev)
      [] x.kind = "rset" ->
           CASE Mutant = "two_signers" ->
                  Approves(pst, x.sg) /\ Approves(pst, x.co) /\ x.co # x.sg
             [] Mutant = "sole_rset" -> Approves(pst, x.sg)
             [] OTHER -> Approves(pst, x.sg) /\ x.co = pst.rk
      [] OTHER ->
           IF Mutant = "no_approves" THEN x.sg \in pst.mem
           ELSE Approves(pst, x.sg)

StateOK(x, pst, id) ==
    IF x.kind = "refound" \/ Mutant = "no_state_check" THEN TRUE
    ELSE x.st = Apply(pst, x.kind, x.sg, x.tgt, x.keep, x.gc, id)

CapsOK(x, pst) ==
    IF x.kind = "add" /\ Mutant # "no_caps_check"
    THEN x.gc \subseteq pst.caps[x.sg]
    ELSE TRUE

BoxesOK(x) ==
    ~NewEpoch(x.kind) \/ Mutant = "no_boxes_check"
    \/ x.boxes = x.st.mem \cup RecBoxes(x.st)

\* Every check but extension, against the parent's state.
ValidAt(i, pst) ==
    /\ SignerOK(V(i), pst)
    /\ StateOK(V(i), pst, i)
    /\ CapsOK(V(i), pst)
    /\ BoxesOK(V(i))

CountOK(c, a) ==
    CASE Mutant = "replay" -> TRUE
      [] Mutant = "replay_equal" -> c >= a
      [] OTHER -> c > a

\* Every check device d makes of version i against the state it extends,
\* its own box included.
ValidFor(d, i, pst) ==
    /\ ValidAt(i, pst)
    /\ (V(i).bad # d \/ Mutant = "apply_badbox")

\* Ruling 119: every entry a re-founding lists that the device's newest
\* state holds gives no more capabilities than that state.
EntriesNoMore(d, i) ==
    LET cmp == IF Mutant = "compare_seen" THEN St(V(i).seen) ELSE St(head[d]) IN
    \/ Mutant = "refound_from_seen"
    \/ \A t \in V(i).st.mem \cap cmp.ever : V(i).st.caps[t] \subseteq cmp.caps[t]

\* The device verifies every version of the re-founding's chain after its
\* own head in order, each against its parent (design 2.10 (4)). On another
\* fork, these are the fork's versions after the last one the device holds:
\* the model assumes that step 1's exception verifies them in order too,
\* which the design does not yet say (rulings 106 and 111, open).
InOrder(d, i) ==
    \/ Mutant = "no_path"
    \/ \A j \in Path(i) \ Path(head[d]) : ValidAt(j, St(V(j).par))

\* Device d, at head h, accepts version i.
Accepts(d, i) ==
    LET h == head[d] IN
    IF V(i).kind = "refound"
    THEN /\ CountOK(V(i).cnt, acc[d])
         /\ ValidFor(d, i, St(h))
         /\ EntriesNoMore(d, i)
         /\ InOrder(d, i)
    ELSE /\ (~stopped[d] \/ Mutant = "no_stop_check")
         /\ V(i).par = h
         /\ V(i).v = V(h).v + 1
         /\ ValidFor(d, i, St(h))

\* A version that extends d's head and fails a check.
Invalid(d, i) ==
    /\ V(i).kind # "refound"
    /\ V(i).par = head[d]
    /\ V(i).v = V(head[d]).v + 1
    /\ ~ValidFor(d, i, St(head[d]))

ValidChain(i) == \A j \in Path(i) \ {1} : ValidAt(j, St(V(j).par))

\* ------------------------------------------------------------------------
\* Applying an accepted version on an honest device.

\* A head moves forward: to a higher refound count, or further on one count.
Forward(old, new) ==
    new.cnt > old.cnt \/ (new.cnt = old.cnt /\ new.v > old.v)

Known == UNION {hremv[e] : e \in HonestDevs}

\* The devices removal r took out: its target and every device its cascade
\* removed (ruling 77).
RemovedBy(r) == St(V(r).par).mem \ St(r).mem

\* The devices a refound names that a removal d accepted had removed,
\* where the person had not seen that removal.
HeldBy(d, x) ==
    IF x.kind # "refound" \/ Mutant = "no_hold" THEN {}
    ELSE {t \in x.st.mem : \E r \in hremv[d] :
            /\ IF Mutant = "target_only_hold" THEN t = V(r).tgt ELSE t \in RemovedBy(r)
            /\ r \notin Path(x.seen)}

\* Posting key e under version j's epoch, by d, gives a target of a removal
\* d accepted a key made at or after that removal, which the person did not
\* answer for.
Leaks(d, j, e, ans) ==
    \E r \in hremv[d] : e >= r /\ RemovedBy(r) \cap V(j).boxes # {} /\ r \notin ans

\* The keys posted under version i's epoch.
PostedFor(i) == {q[2] : q \in {q \in posted : q[1] = i}}

Accept(d, i) ==
    LET x == V(i)
        isRef == x.kind = "refound"
        named == isRef /\ d \in x.st.mem
        got == (IF NewEpoch(x.kind) /\ d \in x.boxes THEN {i} \cup PostedFor(i) ELSE {})
               \cup (IF x.kind = "add" /\ x.tgt = d THEN {St(x.par).eid} ELSE {})
               \cup (IF named THEN x.carry ELSE {})
        hold1 == (hold[d] \cap x.st.mem) \cup HeldBy(d, x)
        ans1 == IF isRef THEN answered[d] \cup {r \in hremv[d] : r \in Path(x.seen)}
                ELSE answered[d]
        \* A named device posts its older keys, and any it held back, only
        \* when it holds no device back.
        post == named /\ Mutant # "no_post"
                /\ (hold1 = {} \/ Mutant = "post_regardless")
        mine == keys[d] \cup {q[2] : q \in owe[d]}
        new == IF post THEN {<<i, e, d>> : e \in mine} ELSE {}
    IN
    /\ head' = [head EXCEPT ![d] = i]
    /\ acc' = [acc EXCEPT ![d] = IF isRef THEN Max({@, x.cnt}) ELSE @]
    /\ keys' = [keys EXCEPT ![d] = @ \cup got]
    /\ stopped' = [stopped EXCEPT ![d] = IF isRef THEN FALSE ELSE @]
    /\ posted' = posted \cup new
    /\ owe' = [owe EXCEPT ![d] =
                 IF post THEN {}
                 ELSE IF named /\ Mutant # "no_post" THEN @ \cup {<<i, e>> : e \in keys[d]}
                 ELSE @]
    /\ leaked' = (leaked \/ \E q \in new : Leaks(d, i, q[2], ans1))
    /\ UNCHANGED heldSealed
    /\ granted' = (granted \/ (isRef /\ \E t \in x.st.mem \cap St(head[d]).ever :
                                     ~(x.st.caps[t] \subseteq St(head[d]).caps[t])))
    /\ stopMoved' = (stopMoved \/ (stopped[d] /\ ~isRef))
    /\ ghostPre' = IF named THEN ghostPre \cup {<<i, e, d>> : e \in keys[d]}
                   ELSE ghostPre
    /\ hremv' = [hremv EXCEPT ![d] =
                   IF x.kind = "remove" /\ x.sg \in HonestDevs THEN @ \cup {i}
                   ELSE @]
    /\ rolled' = (rolled \/ ~Forward(V(head[d]), x))
    /\ replayed' = (replayed \/ (isRef /\ x.cnt <= acc[d] /\ x.st.mem # St(head[d]).mem))
    /\ hold' = [hold EXCEPT ![d] = (@ \cap x.st.mem) \cup HeldBy(d, x)]
    \* A refound the person prepared on a chain showing the removal is the
    \* person's answer for it.
    /\ answered' = [answered EXCEPT ![d] = ans1]
    /\ compared' = {c \in compared : d \notin {c[1], c[2]}}

\* ------------------------------------------------------------------------
\* The relay.

Bearer(d) == d \in St(rhead).mem

\* Rule-following relay: the conditional write, with the signature verified
\* against the signer's key at the head, and every check of the unencrypted record.
Appends(x, i) ==
    /\ ~Liar
    /\ IF Mutant = "relay_any_parent" THEN x.par \in app ELSE x.par = rhead
    /\ x.sg \in St(rhead).mem
    /\ \/ Mutant = "relay_no_checks"
       \/ LET pst == St(x.par) IN
          /\ SignerOK(x, pst) /\ StateOK(x, pst, i) /\ CapsOK(x, pst) /\ BoxesOK(x)

\* Add a signed version to the pool; the rule-following relay appends it if
\* its conditional write holds.
Post(x) ==
    LET i == Len(pool) + 1 IN
    /\ pool' = Append(pool, x)
    /\ IF Appends(x, i)
       THEN /\ app' = app \cup {i}
            /\ rhead' = i
       ELSE UNCHANGED <<app, rhead>>

Mk(p, k, s, co, t, keep, gc, st, boxes) ==
    LET i == Len(pool) + 1 IN
    [v |-> V(p).v + 1, par |-> p, cnt |-> V(p).cnt, kind |-> k, sg |-> s,
     co |-> co, tgt |-> t, keep |-> keep, gc |-> gc, st |-> st,
     eid |-> IF NewEpoch(k) THEN i ELSE 0, boxes |-> boxes,
     path |-> Path(p) \cup {i}, stale |-> (Liar \/ p # rhead),
     known |-> {}, carry |-> {}, seen |-> 0, bad |-> None]

Honest(st, k, s, co, t, keep, gc, p) ==
    LET i == Len(pool) + 1
        nst == Apply(st, k, s, t, keep, gc, i)
    IN Mk(p, k, s, co, t, keep, gc, nst, nst.mem \cup RecBoxes(nst))

Room == Len(pool) < MaxV

Untouched == UNCHANGED <<head, acc, keys, stopped, posted, ghostPre, hremv,
                         rolled, replayed, hold, answered, compared, owe,
                         leaked, heldSealed, granted, stopMoved>>

\* ------------------------------------------------------------------------
\* Honest devices.

\* A member with approves signs on its verified head. The person removes
\* only devices the thief holds, keeps only honest devices in the cascade,
\* and adds only N (after the join).
HonestSign(d) ==
    LET h == head[d]
        st == St(h)
        i == Len(pool) + 1
    IN
    /\ Room
    /\ ~stopped[d]
    /\ Approves(st, d)
    /\ \/ \E t \in st.mem \cap ThiefDevs :
            LET x == Honest(st, "remove", d, None, t,
                            Cascade(st, t, d) \cap HonestDevs, {}, h)
            IN /\ Post(x)
               /\ sealedE' = IF Mutant = "seal_on_sign" THEN sealedE \cup {i}
                             ELSE sealedE
       \/ /\ "N" \notin st.ever
          /\ Post(Honest(st, "add", d, None, "N", {}, st.caps[d], h))
          /\ UNCHANGED sealedE
       \* Scenario "C": the person takes R's approve capability away.
       \/ /\ Scenario = "C"
          /\ \E t \in st.mem \cap ThiefDevs :
               /\ "ap" \in st.caps[t]
               /\ Post(Honest(st, "drop", d, None, t, {}, {}, h))
          /\ UNCHANGED sealedE
       \* The person co-signs with the current recovery key.
       \/ /\ st.rk = "K0"
          /\ Post(Honest(st, "rset", d, st.rk, "K1", {}, {}, h))
            /\ sealedE' = IF Mutant = "seal_on_sign" THEN sealedE \cup {i}
                          ELSE sealedE
    /\ Untouched
    /\ UNCHANGED <<pend, refused, missed>>

\* An uncompromised device seals an item under the epoch of its verified head,
\* unless it holds a device back.
Seal(d) ==
    /\ ~stopped[d]
    /\ (hold[d] = {} \/ Mutant = "seal_while_held")
    /\ d \in St(head[d]).mem
    \* Skip only a stuttering step. A first seal while held must
    \* set heldSealed even if this epoch was already sealed.
    /\ IF St(head[d]).eid \in sealedE THEN hold[d] # {} /\ ~heldSealed ELSE TRUE
    /\ sealedE' = sealedE \cup {St(head[d]).eid}
    /\ heldSealed' = (heldSealed \/ hold[d] # {})
    /\ UNCHANGED <<pool, rhead, app, pend, refused, missed>>
    /\ UNCHANGED <<head, acc, keys, stopped, posted, ghostPre, hremv, rolled,
                   replayed, hold, answered, compared, owe, leaked, granted, stopMoved>>

\* Fetching from the rule-following relay: the next version on its chain
\* after the device's head.
FetchHonest(d) ==
    /\ ~Liar
    /\ Bearer(d)
    /\ \E i \in app :
         /\ V(i).par = head[d]
         /\ IF Accepts(d, i)
            THEN Accept(d, i) /\ UNCHANGED refused
            ELSE /\ refused' = (refused \/ V(i).kind = "refound")
                 \* An invalid version: the head stays, the split is shown.
                 /\ IF Invalid(d, i) /\ ~stopped[d]
                    THEN /\ stopped' = [stopped EXCEPT ![d] = TRUE]
                         /\ UNCHANGED <<head, acc, keys, posted, ghostPre, hremv,
                                        rolled, replayed, hold, answered, compared,
                                        owe, leaked, heldSealed, granted, stopMoved>>
                    ELSE Untouched
    /\ UNCHANGED <<pool, rhead, app, sealedE, pend, missed>>

\* Fetching from a lying relay: any version anyone signed.
FetchLiar(d) ==
    /\ Liar
    /\ \E i \in Ids :
         IF Accepts(d, i) THEN Accept(d, i)
         \* Served an invalid version: the head stays, the split is shown.
         \* Invalid excludes refounds and requires a failed ValidFor.
         ELSE /\ ~stopped[d] /\ Invalid(d, i)
              /\ stopped' = [stopped EXCEPT ![d] = TRUE]
              /\ UNCHANGED <<head, acc, keys, posted, ghostPre, hremv, rolled,
                             replayed, hold, answered, compared, owe, leaked,
                             heldSealed, granted, stopMoved>>
    /\ UNCHANGED <<pool, rhead, app, sealedE, pend, refused, missed>>

\* The person answers a held device on d. Keep: d posts the keys it held
\* back under the re-founding's epoch. Remove: d signs the removal of the
\* held devices it can remove and posts those keys under that removal's
\* epoch, which the removed devices have no box for.
PersonAnswers(d) ==
    LET st == St(head[d])
        hs == hold[d] \cap st.mem \cap ThiefDevs
    IN
    /\ hold[d] # {}
    /\ answered' = [answered EXCEPT ![d] = @ \cup {r \in hremv[d] : RemovedBy(r) \cap hold[d] # {}}]
    /\ hold' = [hold EXCEPT ![d] = {}]
    /\ owe' = [owe EXCEPT ![d] = {}]
    /\ \/ /\ posted' = posted \cup {<<q[1], q[2], d>> : q \in owe[d]}
          /\ UNCHANGED <<pool, rhead, app>>
       \/ /\ Room /\ ~stopped[d] /\ Approves(st, d) /\ hs # {}
          /\ \E t \in hs :
               LET x == Honest(st, "remove", d, None, t,
                               Cascade(st, t, d) \cap HonestDevs, {}, head[d])
               IN /\ Post(x)
                  /\ posted' = posted \cup {<<Len(pool) + 1, q[2], d>> : q \in owe[d]}
    /\ UNCHANGED <<head, acc, keys, stopped, sealedE, pend, ghostPre, hremv,
                   refused, rolled, replayed, missed, compared, leaked, heldSealed, granted, stopMoved>>

\* The relay carries a signed message with d's verified head to e, one way:
\* only e compares, and d learns nothing (the relay may drop the other
\* direction).
Detects(mine, theirs) ==
    \/ V(theirs).v > V(mine).v
    \/ (Mutant # "gh_v_only" /\ V(theirs).v <= V(mine).v)

Deliver(d, e) ==
    LET hd == head[d]
        he == head[e]
        oneChain == hd \in Path(he) \/ he \in Path(hd)
    IN
    /\ d # e
    \* [Next]_vars includes stuttering. A first comparison can matter
    \* even when heads agree or the receiver has already stopped.
    /\ IF Compare /\ <<d, e>> \notin compared THEN TRUE ELSE ~stopped[e] /\ ~oneChain
    /\ stopped' = [stopped EXCEPT ![e] = @ \/ (~oneChain /\ Detects(he, hd))]
    /\ missed' = (missed \/ (~oneChain /\ ~stopped'[e]))
    \* Tracked only with `Compare`, in the configurations that test OneChain;
    \* with a relay that follows its rules OneChainAsWorded is tested instead.
    /\ compared' = IF Compare THEN compared \cup {<<d, e>>} ELSE compared
    /\ UNCHANGED <<pool, rhead, app, head, acc, keys, sealedE, pend, posted,
                   ghostPre, hremv, refused, rolled, replayed, hold, answered,
                   owe, leaked, heldSealed, granted, stopMoved>>

\* ------------------------------------------------------------------------
\* The person's refound: fetched and prepared on device d, then posted.

PersonKey(st) ==
    IF st.rk \in PersonKeys THEN st.rk
    ELSE IF st.prev \in PersonKeys THEN st.prev ELSE None

\* The devices the person is shown removed: the device fetches to the
\* relay's head and shows every device a version after its own head
\* removed, its cascade included, and every device removed at its head.
Shown(d, base) ==
    (UNION {RemovedBy(j) : j \in {j \in Path(base) \ Path(head[d]) : V(j).kind = "remove"}})
    \cup (St(head[d]).ever \ St(head[d]).mem)

Prepare(d) ==
    /\ Room
    /\ pend = {}
    /\ \E base \in Ids :
         /\ IF Liar THEN head[d] \in Path(base) /\ ValidChain(base)
            ELSE IF Mutant = "stale_refound" THEN base = head[d]
            ELSE base = rhead
         /\ PersonKey(St(base)) # None
         /\ LET st == St(base)
                hon == (st.ever \cap HonestDevs) \cup {d}
            \* Any subset of the thief's devices that were ever members
            \* (ruling 77), a puppet without its adder included: the person
            \* cannot tell them from its own. A device the person was shown
            \* removed is not named (the naming screen shows the lineage;
            \* naming it knowingly is the person's choice, which
            \* AddedRemoverHolds leaves out).
            IN \E named \in {hon \cup S : S \in SUBSET ((st.ever \cap ThiefDevs) \ Shown(d, base))} :
                 /\ Cardinality(named \ st.ever) <= 1
                 /\ pend' = {[d |-> d, base |-> base, named |-> named,
                             key |-> PersonKey(st), cnt |-> MaxCnt(base) + 1,
                             known |-> Known,
                             carry |-> keys[d] \cup {St(j).eid : j \in Path(base)}]}
    /\ UNCHANGED <<pool, rhead, app, sealedE, refused, missed>>
    /\ Untouched

RefoundV(p, r) ==
    LET i == Len(pool) + 1
        bst == St(r.base)
        pst == St(p)
        \* Ruling 119: a listed entry is built from the parent's state, the
        \* newest the relay holds, not from the state the person saw.
        nst == [bst EXCEPT !.mem = r.named, !.ever = @ \cup r.named,
                           !.caps = IF Mutant \in {"refound_from_seen", "compare_seen"}
                                    THEN @
                                    ELSE [x \in Devs |-> IF x \in pst.ever THEN pst.caps[x] ELSE @[x]],
                           !.by = [x \in Devs |->
                                     IF x \in r.named \ bst.ever THEN "rec"
                                     ELSE bst.by[x]],
                           !.rk = r.key, !.eid = i,
                           \* The previous-key re-founding ends the hold: the
                           \* displaced key gets no box (ruling 79).
                           !.prev = IF bst.prev # None /\ r.key = bst.prev
                                    THEN IF Mutant = "keep_displaced" THEN bst.rk ELSE None
                                    ELSE bst.prev]
    IN [v |-> V(p).v + 1, par |-> p, cnt |-> r.cnt, kind |-> "refound",
        sg |-> r.key, co |-> None, tgt |-> None, keep |-> {}, gc |-> {},
        st |-> nst, eid |-> i, boxes |-> r.named \cup RecBoxes(nst),
        path |-> Path(p) \cup {i}, stale |-> FALSE, known |-> r.known,
        carry |-> r.carry, seen |-> r.base, bad |-> None]

PostRefound ==
    \E r \in pend :
        /\ pend' = {}
        /\ IF Liar
           THEN /\ pool' = Append(pool, RefoundV(r.base, r))
                /\ UNCHANGED <<rhead, app, refused>>
           ELSE LET ok == /\ (r.key = St(rhead).rk \/ r.key = St(rhead).prev)
                          /\ (Mutant # "bearer" \/ Bearer(r.d))
                          /\ (Mutant # "race" \/ r.base = rhead)
                    stale == r.cnt <= MaxCnt(rhead)
                IN IF ok /\ ~stale
                   THEN /\ pool' = Append(pool, RefoundV(rhead, r))
                        /\ app' = app \cup {Len(pool) + 1}
                        /\ rhead' = Len(pool) + 1
                        /\ UNCHANGED refused
                   \* Refused because the person's own recovery_set moved the key
                   \* on: the person signs again with the new key.
                   ELSE /\ refused' = (refused \/ (~stale /\ ~(r.key # St(rhead).rk
                                                   /\ St(rhead).rk \in PersonKeys)))
                        /\ UNCHANGED <<pool, rhead, app>>
        /\ UNCHANGED <<sealedE, missed>>
        /\ Untouched

\* ------------------------------------------------------------------------
\* The thief: signs with any key it holds, on any version, anything a member
\* could sign there, and some versions no member may sign.

BadOf(lie) ==
    IF \E b \in HonestDevs : lie = "bad" \o b
    THEN CHOOSE b \in HonestDevs : lie = "bad" \o b ELSE None

\* Scenario "H": the thief holds KT, the current key, and can re-found at
\* any parent (with a lying relay) or at the relay's head, naming its own
\* devices only and optionally the new key KT2. A rule-following relay
\* checks the key and the count as for the person's re-founding.
ThiefRefound ==
    /\ Scenario = "H" /\ Room
    \* On a chain every version of which is valid, as for the person's
    \* re-founding with a lying relay (Prepare).
    /\ \E p \in (IF Liar THEN {q \in Ids : ValidChain(q)} ELSE {rhead}),
         named \in (SUBSET ThiefDevs) \ {{}}, nk \in {None, "KT2"} :
       \* The thief signs with either key it holds, at any parent; devices
       \* verify the path in order (InOrder).
       \E k \in {"KT", "KT2"} :
         LET r == [d |-> "R", base |-> p, named |-> named, key |-> k,
                   cnt |-> MaxCnt(p) + 1, known |-> {},
                   carry |-> {St(j).eid : j \in Path(p)}]
             v == RefoundV(p, r)
             nst == [v.st EXCEPT !.rk = IF nk = None THEN @ ELSE nk]
             x == [v EXCEPT !.st = nst, !.boxes = named \cup RecBoxes(nst)]
         IN IF Liar
            THEN /\ pool' = Append(pool, x)
                 /\ UNCHANGED <<rhead, app>>
            \* A rule-following relay checks the key and the count (MaxCnt(p)
            \* + 1, p = rhead) as for the person's.
            ELSE /\ (k = St(rhead).rk \/ k = St(rhead).prev)
                 /\ pool' = Append(pool, x)
                 /\ app' = app \cup {Len(pool) + 1}
                 /\ rhead' = Len(pool) + 1
    /\ UNCHANGED <<sealedE, pend, refused, missed>>
    /\ Untouched

ThiefSign ==
    /\ Room
    \* A rule-following relay appends only at its head, so the thief's
    \* versions on unappended parents change nothing; a lying relay can
    \* deliver those.
    /\ \E p \in (IF Liar THEN Ids ELSE app), s \in ThiefDevs :
         LET st == St(p) IN
         \* Any key of a member signs; whether the member was entitled is
         \* for the devices to check.
         /\ s \in st.mem
         /\ \/ \E t \in st.mem \ {s},
                    lie \in {"none", "state", "boxes"} \cup
                           (IF BadBox THEN {"bad" \o b : b \in HonestDevs} ELSE {}) :
                 \E keep \in {{}, Cascade(st, t, s) \cap ThiefDevs} :
                   LET x == Honest(st, "remove", s, None, t, keep, {}, p)
                       y == CASE lie = "state" ->
                                   [x EXCEPT !.st.mem = @ \ HonestDevs,
                                             !.boxes = (@ \ HonestDevs)]
                              [] lie = "boxes" -> [x EXCEPT !.boxes = @ \cup {t}]
                              [] lie = "none" -> x
                              \* Valid in every unencrypted field; the box for
                              \* an uncompromised member it keeps does not open.
                              [] OTHER -> [x EXCEPT !.bad = BadOf(lie)]
                   IN /\ lie \in {"none", "state", "boxes"} \/ BadOf(lie) \in x.st.mem
                      /\ Post(y)
            \/ \E t \in Puppets \ st.ever, gc \in {{}, {"ap"}, Caps} :
                 Post(Honest(st, "add", s, None, t, {}, gc, p))
            \* The thief cannot co-sign with the person's recovery key; it
            \* co-signs with a member key it holds.
            \/ \E co \in ThiefDevs :
                 /\ co \in st.mem
                 /\ st.rk # "KT"
                 /\ Post(Honest(st, "rset", s, co, "KT", {}, {}, p))
    /\ UNCHANGED <<sealedE, pend, refused, missed>>
    /\ Untouched

\* ------------------------------------------------------------------------

Init ==
    /\ pool = <<StartV>>
    /\ rhead = 1
    /\ app = {1}
    /\ head = [d \in HonestDevs |-> 1]
    /\ acc = [d \in HonestDevs |-> 0]
    /\ keys = [d \in HonestDevs |-> IF d \in StartMem THEN {1} ELSE {}]
    /\ stopped = [d \in HonestDevs |-> FALSE]
    /\ sealedE = {}
    /\ pend = {}
    /\ posted = {}
    /\ ghostPre = {}
    /\ hremv = [d \in HonestDevs |-> {}]
    /\ refused = FALSE
    /\ rolled = FALSE
    /\ replayed = FALSE
    /\ missed = FALSE
    /\ hold = [d \in HonestDevs |-> {}]
    /\ answered = [d \in HonestDevs |-> {}]
    /\ compared = {}
    /\ owe = [d \in HonestDevs |-> {}]
    /\ leaked = FALSE
    /\ heldSealed = FALSE
    /\ granted = FALSE
    /\ stopMoved = FALSE

Next ==
    \/ \E d \in HonestDevs :
         \/ HonestSign(d)
         \/ Seal(d)
         \/ FetchHonest(d)
         \/ FetchLiar(d)
         \/ Prepare(d)
         \/ PersonAnswers(d)
    \/ \E d, e \in HonestDevs : Deliver(d, e)
    \/ PostRefound
    \/ ThiefSign
    \/ ThiefRefound

Spec == Init /\ [][Next]_vars

\* ------------------------------------------------------------------------
\* Properties (one sentence each in sync-models.md).

Chain(d) == Path(head[d])

OnOneChain(d, e) == head[d] \in Chain(e) \/ head[e] \in Chain(d)

\* A device that received another's head (since either last moved) holds the
\* same chain or shows the split.
OneChain ==
    \A d, e \in HonestDevs :
        <<d, e>> \in compared => (OnOneChain(d, e) \/ stopped[e])

\* As first worded, for all devices: false with a lying relay.
OneChainAsWorded ==
    \A d, e \in HonestDevs : \A x \in Chain(d), y \in Chain(e) :
        (x # y /\ V(x).v = V(y).v) => (stopped[d] /\ stopped[e])

\* A head moves only forward.
NoRollback == ~rolled

\* Every accepted version is signed by a member entitled at its parent:
\* with approves, and for an immediate recovery_set co-signed by the current
\* recovery key; a refound by the current recovery key.
SignerEntitled ==
    \A d \in HonestDevs : \A i \in Chain(d) \ {1} :
        LET x == V(i)
            pst == St(x.par)
        IN CASE x.kind = "refound" -> x.sg = pst.rk \/ (pst.prev # None /\ x.sg = pst.prev)
             [] x.kind = "rset" -> Approves(pst, x.sg) /\ x.co = pst.rk
             [] OTHER -> Approves(pst, x.sg)

\* Nothing signed on a parent older than the relay's head is on any chain.
StaleSignerVoid ==
    ~Liar => \A d \in HonestDevs : \A i \in Chain(d) : ~(i > 1 /\ V(i).stale)

\* A removal by an honest device keeps its target out of every later state,
\* unless a refound the person prepared before any honest device had applied
\* that removal, and appended after it, names the target.
AddedRemoverHolds ==
    \A d \in HonestDevs : \A r \in hremv[d] :
        V(r).tgt \in St(head[d]).mem =>
            \E f \in Chain(d) :
                /\ V(f).kind = "refound"
                /\ V(r).tgt \in V(f).st.mem
                /\ r \in Path(f)
                /\ r \notin V(f).known

\* After a removal, the cascade minus keep leaves and no other member changes.
CascadeApplied ==
    \A d \in HonestDevs : \A i \in Chain(d) :
        V(i).kind = "remove" =>
            LET pst == St(V(i).par) IN
            V(i).st.mem = pst.mem \ ({V(i).tgt} \cup
                                     (Cascade(pst, V(i).tgt, V(i).sg) \ V(i).keep))

\* No member holds a cap its granter lacked.
CapsBounded ==
    \A d \in HonestDevs : \A i \in Chain(d) :
        V(i).kind = "add" => V(i).gc \subseteq St(V(i).par).caps[V(i).sg]

\* Every epoch is sealed to exactly the members after its version and the
\* recovery key.
EpochToMembersOnly ==
    \A d \in HonestDevs : \A i \in Chain(d) :
        NewEpoch(V(i).kind) => V(i).boxes = V(i).st.mem \cup RecBoxes(V(i).st)

\* After a refound, every key a named device held when it accepted is
\* carried by the refound, posted by that device, or held back while it
\* holds a device back.
Resealed ==
    \A g \in ghostPre :
        \/ g[2] \in V(g[1]).carry
        \/ \E q \in posted : q[2] = g[2] /\ q[3] = g[3]
        \/ <<g[1], g[2]>> \in owe[g[3]]

\* A removed device never obtains, from a device that accepted its removal,
\* an epoch key made at or after that removal, unless the person answered
\* for that removal there.
RemovedGetsNoLaterKey == ~leaked

\* A device seals nothing while it holds a device back.
\* Ruling 119: no device accepts a re-founding that gives a listed entry
\* more capabilities than the newest state it held.
RefoundGrantsNothing == ~granted

\* A device showing "different device lists" takes only a re-founding: its
\* head never moves by any other version while it shows the split.
StoppedTakesOnlyRefound == ~stopMoved

\* Witness (reach): a device accepts a re-founding whose person saw a state
\* with more capabilities for a listed device than its parent has. Must fail.
NeverRefoundOverDrop ==
    ~\E d \in HonestDevs : \E i \in Chain(d) :
        /\ V(i).kind = "refound"
        /\ \E t \in V(i).st.mem \cap St(V(i).par).ever :
              ~(St(V(i).seen).caps[t] \subseteq St(V(i).par).caps[t])

HeldSealsNothing == ~heldSealed

\* With a rule-following relay, no item is sealed under an epoch whose
\* version the relay did not append.
NoSealUnderRefused == ~Liar => sealedE \subseteq app

\* A device that receives the head of a device on a different chain stops.
SplitShown == ~missed

\* Of several versions on one head, the relay appends one.
RaceOneWins ==
    \A i, j \in app : (i # j) => V(i).par # V(j).par

\* With a rule-following relay and no members-only change confirmed (this
\* model has none; GroupRecovery.tla has the change), the person's recovery
\* key stays current and the person's refound is appended unless a higher
\* count is on the chain, and accepted by every device that fetches it.
AlwaysRecoverable ==
    ~Liar => (PersonKey(St(rhead)) # None /\ ~refused)

\* The recovery key changes only by a refound signed with the current key or
\* an immediate recovery_set co-signed with it (the third path, the
\* members-only change after its wait, is in GroupRecovery.tla).
RecoveryKeyKept ==
    \A d \in HonestDevs : \A i \in Chain(d) \ {1} :
        V(i).st.rk # St(V(i).par).rk =>
            \/ V(i).kind = "refound" /\ V(i).sg \in {St(V(i).par).rk, St(V(i).par).prev}
            \/ V(i).kind = "rset" /\ V(i).co = St(V(i).par).rk
               /\ Approves(St(V(i).par), V(i).sg)

\* On every device that accepted a removal, its target and every device its
\* cascade removed are held back whenever a later state names them again,
\* unless the person answered for that
\* removal: on that device, or by preparing the re-founding on a chain that
\* showed it.
RemovalBindsSeen ==
    \A d \in HonestDevs : \A r \in hremv[d] : \A t \in RemovedBy(r) :
        t \in St(head[d]).mem => (t \in hold[d] \/ r \in answered[d])

\* No device's head is a version that fails a check, its own box included.
InvalidNeverHead ==
    \A d \in HonestDevs :
        LET h == head[d] IN
        /\ V(h).bad # d
        /\ (h = 1 \/ V(h).kind = "refound" \/ ValidAt(h, St(V(h).par)))

\* A rule-following relay appends nothing that fails a check of the unencrypted
\* record.
RelayRefusesInvalid ==
    ~Liar => \A i \in app \ {1} :
        V(i).kind = "refound" \/ ValidAt(i, St(V(i).par))

\* A refound at or below an accepted count never changes a device's state.
RefoundNotReplayed == ~replayed

\* Every property that holds with any relay.
\* (OneChain is tested in its own configurations, with `Compare`.)
AnyRelay ==
    /\ NoRollback /\ SignerEntitled /\ CascadeApplied /\ CapsBounded
    /\ EpochToMembersOnly /\ Resealed /\ SplitShown /\ RecoveryKeyKept
    /\ RefoundNotReplayed /\ RemovalBindsSeen /\ InvalidNeverHead
    /\ RemovedGetsNoLaterKey /\ HeldSealsNothing

\* With a rule-following relay, also these.
Safety ==
    /\ AnyRelay /\ OneChainAsWorded /\ StaleSignerVoid /\ AddedRemoverHolds
    /\ NoSealUnderRefused /\ RaceOneWins /\ RelayRefusesInvalid

\* Witnesses: states the passing configurations must reach.
NeverRefounded == \A d \in HonestDevs : \A i \in Chain(d) : V(i).kind # "refound"
NeverThiefFirst ==
    \A d \in HonestDevs : ~(\E i \in Chain(d) : V(i).kind = "remove"
                              /\ V(i).sg \in ThiefDevs /\ V(i).tgt \in HonestDevs)
NeverCascadeKept ==
    \A d \in HonestDevs : \A i \in Chain(d) :
        ~(V(i).kind = "remove" /\ V(i).keep # {})
\* Ruling 79: after the person's re-founding with the held previous key, no
\* epoch an uncompromised device accepted on that chain is sealed to the key
\* it displaced.
NoEpochToDisplaced ==
    \A d \in HonestDevs : \A i \in Chain(d) : \A j \in Path(i) :
        (/\ V(j).kind = "refound"
         /\ St(V(j).par).prev # None /\ V(j).sg = St(V(j).par).prev)
            => ("rec:" \o St(V(j).par).rk) \notin V(i).boxes

\* Ruling 79's witness: a plain removal of the proposer during the hold
\* still seals to the thief's key.
NeverRemovalSealsToHeld ==
    ~\E d \in HonestDevs : \E i \in Chain(d) :
        V(i).kind = "remove" /\ V(i).tgt = "R" /\ "rec:KT" \in V(i).boxes

\* Ruling 77: a device holds back a puppet, which only a cascade removed.
NeverPuppetHeld == \A d \in HonestDevs : hold[d] \cap Puppets = {}

NeverSplitShown == \A d \in HonestDevs : ~stopped[d]
\* One device shows the split while the other, on another chain, does not.
NeverOneSided ==
    ~\E d, e \in HonestDevs : stopped[e] /\ ~stopped[d] /\ ~OnOneChain(d, e)
NeverAddedN == \A d \in HonestDevs : "N" \notin St(head[d]).mem
NeverHeld == \A d \in HonestDevs : hold[d] = {}
NeverBadBoxRefused ==
    \A d \in HonestDevs : ~(stopped[d] /\ \E i \in Ids : V(i).bad = d /\ V(i).par = head[d])
NeverRsetByPerson == \A d \in HonestDevs : St(head[d]).rk # "K1"
=============================================================================
