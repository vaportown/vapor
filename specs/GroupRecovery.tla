---------------------------- MODULE GroupRecovery ----------------------------
(*
 * Replacing a lost recovery key: the members-only change that waits, its
 * confirmation, cancel, and hold, against a thief holding a member device.
 *
 * The group is one chain of versions at the relay; GroupChain.tla covers the
 * chain's ordering, races, and splits, and this model keeps only what the
 * recovery paths need. Each state holds the members, the version each was
 * added at, the current recovery key `rk`, the pending change `rp` (None, or
 * the proposal's index, its signer, its key, and the members at its parent),
 * and the held change `rprev` (None, or the previous key, the confirmation's
 * index, and the proposal-time members).
 *
 * Devices. P is uncompromised: a member from the start, in the person's hand. R is a
 * member whose keys a thief holds; it may add puppets (`Puppets`), before or
 * after a proposal, and sign anything a member key signs. The person holds
 * the recovery key K0 (and K1 after an immediate change); the thief never
 * holds a recovery key the person made.
 *
 * Kinds: propose (a members-only recovery_set, valid only while nothing is
 * pending), confirm (by a member added before the proposal, appended only
 * once the relay's clock is `W` past the proposal's), cancel (any member),
 * final (any member, once every proposal-time member reported its own wait
 * over or `F` has passed since the confirmation), rset_now (a member
 * co-signed by the current recovery key), refound (the current key, or the
 * previous key while the change is held), add, and remove (which ends a
 * pending change whose proposer it removes).
 *
 * Time. `T` is true time. A rule-following relay's clock is `T`: it records
 * `T` as each version's `at` and reports it in every answer. A lying relay
 * (`Liar`) appends whatever it likes, records any `at`, and reports any time;
 * it cannot sign. P's wall clock is `T` plus an offset that it may lower
 * (ClockBack) and, with `Jumps`, raise. P records, at its first sight of a
 * proposal (or of the confirmation, if it sees both together), true time,
 * its wall clock, and the relay's reported time. Its elapsed count is the
 * smaller of its wall-clock elapsed time (zero if negative) and the relay's
 * reported elapsed time. Jumps and a lying relay are not combined: the design
 * states that both clocks wrong in the same direction shorten the count.
 *
 * `Mutant` changes one part of one rule:
 *   "confirm_any"           a device added after the proposal may confirm it
 *   "no_wait"               the relay appends a confirmation at once, and
 *                           devices accept it whatever its served times
 *   "no_cancel_on_refound"  a refound leaves the pending change in place
 *   "relay_time_only"       P's count is the relay's reported time alone
 *   "dnow_only"             P's count is its wall clock alone
 *   "relay_drops_prev"      the relay verifies a refound against the current
 *                           key only, from the confirmation on
 *   "final_early"           the relay appends a final without the reports or
 *                           the time
 *)
EXTENDS Integers, FiniteSets, Sequences

CONSTANTS Liar, Mutant, W, F, MaxT, MaxV, Jumps, Puppets

None == "none"
NoRp == [prop |-> 0, by |-> None, key |-> None, pmem |-> {}]
NoPrev == [key |-> None, conf |-> 0, mem |-> {}]
NoSeen == [p |-> 0, t |-> 0, d |-> 0, r |-> 0]
Honest == {"P"}
Thief == {"R"} \cup Puppets
Devs == Honest \cup Thief
PersonKeys == {"K0", "K1"}
MaxOff == 2
\* The times a lying relay records (and, with MaxT + W, reports): the
\* extremes only, a bound on the state space. A device's count shortens
\* when the reported time runs ahead after its first sight, which these
\* allow at once; intermediate lies are not explored.
LieTimes == {0, MaxT}

StartSt == [mem |-> {"R", "P"}, added |-> [d \in Devs |-> 0], rk |-> "K0",
            rp |-> NoRp, rprev |-> NoPrev, cnt |-> 0]
StartV == [kind |-> "start", sg |-> None, arg |-> None, at |-> 0, st |-> StartSt]

VARIABLES
    ch,       \* the relay's chain of versions (index 1 is the start)
    T,        \* true time
    pos,      \* the index of each uncompromised device's head
    acc,      \* indices each uncompromised device accepted
    stopped,  \* uncompromised devices showing a split
    off,      \* each uncompromised device's wall clock less true time
    rrep,     \* the relay time last reported to each uncompromised device
    seen,     \* first sight of the proposal: None or [p, t, d, r]
    prevk,    \* the previous key each uncompromised device keeps for its count
    rw,       \* the confirmation each uncompromised device reported its wait over for
    acted,    \* proposals pending or held when the person acted
    lastPrev, \* the relay's latest held change, kept after it is final
    prevRefused \* the relay refused the previous key before the change was final

vars == <<ch, T, pos, acc, stopped, off, rrep, seen, prevk, rw, acted,
          lastPrev, prevRefused>>

Len1 == Len(ch)
Ids == 1..Len1
Hd == ch[Len1]
St(i) == ch[i].st
DevSt(d) == St(pos[d])

Max2(a, b) == IF a >= b THEN a ELSE b
Min2(a, b) == IF a <= b THEN a ELSE b

\* ------------------------------------------------------------------------
\* The effect of a version on the state it extends.

Effect(st, k, s, a, i) ==
    CASE k = "propose" ->
           [st EXCEPT !.rp = [prop |-> i, by |-> s, key |-> a, pmem |-> st.mem]]
      [] k = "confirm" ->
           [st EXCEPT !.rk = st.rp.key, !.rp = NoRp,
                      !.rprev = [key |-> st.rk, conf |-> i, mem |-> st.rp.pmem]]
      [] k = "cancel" -> [st EXCEPT !.rp = NoRp]
      [] k = "final" -> [st EXCEPT !.rprev = NoPrev]
      [] k = "rset_now" -> [st EXCEPT !.rk = a, !.rp = NoRp]
      [] k = "add" -> [st EXCEPT !.mem = @ \cup {a}, !.added[a] = i]
      [] k = "remove" ->
           [st EXCEPT !.mem = @ \ {a},
                      !.rp = IF st.rp.prop # 0 /\ st.rp.by = a THEN NoRp ELSE @]
      [] k = "refound" ->
           \* Signed with the previous key: the change is cancelled.
           IF st.rprev.conf # 0 /\ a = st.rprev.key /\ a # st.rk
           THEN [st EXCEPT !.mem = s, !.rk = a, !.rprev = NoPrev,
                           !.rp = NoRp, !.cnt = @ + 1]
           ELSE [st EXCEPT !.mem = s, !.cnt = @ + 1,
                           !.rp = IF Mutant = "no_cancel_on_refound" THEN @ ELSE NoRp]
      [] OTHER -> st

\* Every uncompromised proposal-time member reported the confirmation's wait over.
AllReported(c, st) ==
    \A m \in st.rprev.mem \cap Honest : rw[m] = c

\* The checks of a version x at index i on state st, at time now (the
\* relay's own, or the served `at` a device reads).
Valid(st, x, now) ==
    LET k == x.kind IN
    CASE k = "propose" -> x.sg \in st.mem /\ st.rp.prop = 0
      [] k = "confirm" ->
           /\ x.sg \in st.mem
           /\ st.rp.prop # 0 /\ st.rp.prop = x.arg
           /\ (Mutant = "confirm_any" \/ st.added[x.sg] < x.arg)
           /\ (Mutant = "no_wait" \/ now >= ch[x.arg].at + W)
      [] k = "cancel" -> x.sg \in st.mem /\ st.rp.prop # 0 /\ st.rp.prop = x.arg
      [] k = "final" ->
           /\ x.sg \in st.mem
           /\ st.rprev.conf # 0 /\ st.rprev.conf = x.arg
           /\ (Mutant = "final_early" \/ AllReported(x.arg, st)
               \/ now >= ch[x.arg].at + F)
      [] k = "rset_now" -> x.sg \in st.mem
      [] k = "add" -> x.sg \in st.mem /\ x.arg \notin st.mem
      [] k = "remove" -> x.sg \in st.mem /\ x.arg \in st.mem
      [] OTHER -> FALSE

\* What even a lying relay's chain must satisfy for the state to be defined:
\* the version names what it acts on. The checks a device makes beyond this
\* (signer, time, the one-pending rule) a lying relay may skip.
Formed(st, x) ==
    CASE x.kind \in {"confirm", "cancel"} -> st.rp.prop # 0 /\ st.rp.prop = x.arg
      [] x.kind = "final" -> st.rprev.conf # 0 /\ st.rprev.conf = x.arg
      [] x.kind = "add" -> x.arg \notin st.mem
      [] x.kind = "remove" -> x.arg \in st.mem
      [] OTHER -> TRUE

\* The relay's check of a refound signed with key a.
RelayKeyOK(st, a) ==
    \/ a = st.rk
    \/ st.rprev.conf # 0 /\ a = st.rprev.key /\ Mutant # "relay_drops_prev"

\* ------------------------------------------------------------------------
\* P's count and hold.

Elapsed(d) ==
    IF seen[d].p = 0 THEN 0
    ELSE LET wall == Max2(T + off[d] - seen[d].d, 0)
             rel == rrep[d] - seen[d].r
         IN CASE Mutant = "relay_time_only" -> rel
              [] Mutant = "dnow_only" -> wall
              [] OTHER -> Min2(wall, rel)

\* The previous key d honours: its own, kept for its count, or the chain's.
PrevKey(d) ==
    IF prevk[d] # None THEN prevk[d]
    ELSE IF DevSt(d).rprev.conf # 0 THEN DevSt(d).rprev.key ELSE None

Held(d) ==
    \/ DevSt(d).rprev.conf # 0
    \/ prevk[d] # None /\ Elapsed(d) < W

\* d accepts a refound signed with key a.
DevKeyOK(d, a) == a = DevSt(d).rk \/ (Held(d) /\ a = PrevKey(d))

\* ------------------------------------------------------------------------

Init ==
    /\ ch = <<StartV>>
    /\ T = 0
    /\ pos = [d \in Honest |-> 1]
    /\ acc = [d \in Honest |-> {1}]
    /\ stopped = [d \in Honest |-> FALSE]
    /\ off = [d \in Honest |-> 0]
    /\ rrep = [d \in Honest |-> 0]
    /\ seen = [d \in Honest |-> NoSeen]
    /\ prevk = [d \in Honest |-> None]
    /\ rw = [d \in Honest |-> 0]
    /\ acted = {}
    /\ lastPrev = NoPrev
    /\ prevRefused = FALSE

Tick ==
    /\ T < MaxT
    /\ T' = T + 1
    /\ UNCHANGED <<ch, pos, acc, stopped, off, rrep, seen, prevk, rw, acted,
                   lastPrev, prevRefused>>

ClockBack(d) ==
    /\ off[d] > -MaxOff
    /\ off' = [off EXCEPT ![d] = @ - 1]
    /\ UNCHANGED <<ch, T, pos, acc, stopped, rrep, seen, prevk, rw, acted,
                   lastPrev, prevRefused>>

ClockJump(d) ==
    /\ Jumps /\ ~Liar
    /\ off[d] < MaxOff
    /\ off' = [off EXCEPT ![d] = MaxOff]
    /\ UNCHANGED <<ch, T, pos, acc, stopped, rrep, seen, prevk, rw, acted,
                   lastPrev, prevRefused>>

Room == Len1 < MaxV

\* The relay receives version x: a rule-following relay appends it at time T
\* if it is valid at its head; a lying relay appends it with any `at`.
Offer(x) ==
    /\ Room
    /\ IF Liar
       THEN /\ Formed(Hd.st, x)
            /\ \E at \in LieTimes : ch' = Append(ch, [x EXCEPT !.at = at,
                                     !.st = Effect(Hd.st, x.kind, x.sg, x.arg, Len1 + 1)])
       ELSE /\ Valid(Hd.st, x, T)
            /\ ch' = Append(ch, [x EXCEPT !.at = T,
                                 !.st = Effect(Hd.st, x.kind, x.sg, x.arg, Len1 + 1)])
    /\ lastPrev' = IF x.kind = "confirm" /\ ~Liar
                   THEN [key |-> Hd.st.rk, conf |-> Len1 + 1, mem |-> Hd.st.rp.pmem]
                   ELSE lastPrev

Mk(k, s, a) == [kind |-> k, sg |-> s, arg |-> a, at |-> 0, st |-> StartSt]

\* The thief signs with any member key it holds. A rule-following relay
\* appends only what is valid; a lying relay appends anything, and devices
\* check.
ThiefSign ==
    /\ \E s \in Thief :
         LET st == Hd.st IN
         /\ s \in st.mem
         /\ \/ Offer(Mk("propose", s, "KT"))
            \/ \E p \in Ids : ch[p].kind = "propose" /\ Offer(Mk("confirm", s, p))
            \/ \E c \in Ids : ch[c].kind = "confirm" /\ Offer(Mk("final", s, c))
            \/ \E x \in Puppets : Offer(Mk("add", s, x))
            \/ Offer(Mk("remove", s, "P"))
    /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevk, rw, acted,
                   prevRefused>>

\* What is pending or held at the relay's head when the person acts.
Open == (IF Hd.st.rp.prop # 0 THEN {Hd.st.rp.prop} ELSE {})
        \cup (IF Hd.st.rprev.conf # 0 THEN {ch[Hd.st.rprev.conf].arg} ELSE {})

\* The person cancels from P, which shows the pending change.
PersonCancel(d) ==
    /\ ~stopped[d]
    /\ d \in Hd.st.mem
    /\ DevSt(d).rp.prop # 0
    /\ Offer(Mk("cancel", d, DevSt(d).rp.prop))
    /\ acted' = acted \cup Open
    /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevk, rw, prevRefused>>

\* The person replaces the recovery key at once, co-signing with it on P.
PersonRsetNow(d) ==
    /\ ~stopped[d]
    /\ d \in Hd.st.mem
    /\ DevSt(d).rk = "K0"
    /\ Hd.st.rk = "K0"
    /\ Offer(Mk("rset_now", d, "K1"))
    /\ acted' = acted \cup Open
    /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevk, rw, prevRefused>>

\* The person re-founds with a recovery key it holds, needing no bearer.
\* The recovery key the person holds: K0, or K1 once it replaced K0 with it.
PersonHolds == IF \E j \in Ids : ch[j].kind = "rset_now" THEN {"K1"} ELSE {"K0"}

\* The person names the devices that stay (carried in the version's `sg`
\* field): P alone, or P and R when it does not know R is stolen.
PersonRefound ==
    \E a \in PersonHolds, keep \in {Honest, Honest \cup {"R"}} :
        /\ Room
        /\ acted' = acted \cup Open
        /\ LET x == Mk("refound", keep, a)
               ok == RelayKeyOK(Hd.st, a)
           IN IF Liar
              THEN /\ \E at \in LieTimes :
                        ch' = Append(ch, [x EXCEPT !.at = at,
                                          !.st = Effect(Hd.st, "refound", keep, a, Len1 + 1)])
                   /\ UNCHANGED prevRefused
              ELSE IF ok
              THEN /\ ch' = Append(ch, [x EXCEPT !.at = T,
                                        !.st = Effect(Hd.st, "refound", keep, a, Len1 + 1)])
                   /\ UNCHANGED prevRefused
              ELSE /\ UNCHANGED ch
                   \* Refused although the key is the previous one of a change
                   \* that is not final by the relay's own records.
                   /\ prevRefused' = (prevRefused \/
                        (/\ lastPrev.conf # 0 /\ a = lastPrev.key
                         /\ ~(\A m \in lastPrev.mem \cap Honest : rw[m] = lastPrev.conf)
                         /\ T < ch[lastPrev.conf].at + F))
        /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevk, rw, lastPrev>>

\* P fetches: the next version, or, while stopped, any later refound. A
\* rule-following relay serves only a device with a bearer and reports T; a
\* lying relay serves anyone and reports any time.
Fetch(d) ==
    \E i \in Ids, r \in (IF Liar THEN LieTimes \cup {MaxT + W} ELSE {T}) :
        LET x == ch[i]
            st == DevSt(d)
            isRef == x.kind = "refound"
            ok == IF isRef THEN x.st.cnt > st.cnt /\ DevKeyOK(d, x.arg)
                  ELSE Valid(st, x, x.at)
            \* A proposal-time member's first sight of the proposal.
            p == IF x.kind = "propose" THEN i
                 ELSE IF x.kind = "confirm" THEN x.arg ELSE 0
            pm == IF x.kind = "propose" THEN st.mem
                  ELSE IF x.kind = "confirm" /\ st.rp.prop # 0 THEN st.rp.pmem ELSE {}
            first == p # 0 /\ d \in pm /\ (seen[d].p = 0 \/ seen[d].p # p)
        IN
        /\ Liar \/ d \in Hd.st.mem
        /\ IF stopped[d] THEN isRef /\ i > pos[d] ELSE i = pos[d] + 1
        /\ rrep' = [rrep EXCEPT ![d] = r]
        /\ IF ok
           THEN /\ pos' = [pos EXCEPT ![d] = i]
                /\ acc' = [acc EXCEPT ![d] = @ \cup {i}]
                /\ stopped' = [stopped EXCEPT ![d] = FALSE]
                /\ seen' = [seen EXCEPT ![d] =
                              IF first THEN [p |-> p, t |-> T, d |-> T + off[d], r |-> r]
                              ELSE IF isRef /\ x.st.rprev.conf = 0 THEN NoSeen
                              ELSE @]
                /\ prevk' = [prevk EXCEPT ![d] =
                              IF x.kind = "confirm" /\ d \in pm THEN st.rk
                              ELSE IF isRef /\ x.st.rprev.conf = 0 THEN None
                              ELSE @]
           ELSE /\ stopped' = [stopped EXCEPT ![d] = TRUE]
                /\ UNCHANGED <<pos, acc, seen, prevk>>
        /\ UNCHANGED <<ch, T, off, rw, acted, lastPrev, prevRefused>>

\* P reports, in the head it carries, that its own wait is over.
Report(d) ==
    /\ seen[d].p # 0
    /\ DevSt(d).rprev.conf # 0
    /\ d \in DevSt(d).rprev.mem
    /\ Elapsed(d) >= W
    /\ rw[d] # DevSt(d).rprev.conf
    /\ rw' = [rw EXCEPT ![d] = DevSt(d).rprev.conf]
    /\ UNCHANGED <<ch, T, pos, acc, stopped, off, rrep, seen, prevk, acted,
                   lastPrev, prevRefused>>

Next ==
    \/ Tick
    \/ ThiefSign
    \/ PersonRefound
    \/ \E d \in Honest :
         \/ ClockBack(d) \/ ClockJump(d) \/ Fetch(d) \/ Report(d)
         \/ PersonCancel(d) \/ PersonRsetNow(d)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* On every uncompromised proposal-time member that saw the proposal, the previous
\* recovery key works until that device has itself shown the proposal for
\* the wait, whatever the relay and the thief do.
PreviousKeyHonoured ==
    \A d \in Honest :
        (prevk[d] # None /\ seen[d].p # 0 /\ T - seen[d].t < W)
            => DevKeyOK(d, prevk[d])

\* A rule-following relay accepts a refound with the previous key until every
\* proposal-time member reported or F has passed since the confirmation.
FinalOnlyAfterReports == ~prevRefused

\* With a rule-following relay, no confirmation is appended before the wait.
PendingWaits ==
    ~Liar => \A i \in Ids :
        ch[i].kind = "confirm" => ch[i].at >= ch[ch[i].arg].at + W

\* No confirmation a device accepted is signed by a device added at or after
\* the proposal.
PuppetNeverConfirms ==
    \A d \in Honest : \A i \in acc[d] :
        ch[i].kind = "confirm" => St(i - 1).added[ch[i].sg] < ch[i].arg

\* Once a device accepted a cancel, refound, immediate change, or the
\* proposer's removal after a proposal, it accepts no confirmation of it.
Ends(j, p) ==
    \/ ch[j].kind = "cancel" /\ ch[j].arg = p
    \/ ch[j].kind \in {"refound", "rset_now"}
    \/ ch[j].kind = "remove" /\ ch[j].arg = ch[p].sg
RecoveryCancels ==
    \A d \in Honest : \A i, j \in acc[d] :
        (ch[i].kind = "confirm" /\ j < i /\ j > ch[i].arg) => ~Ends(j, ch[i].arg)

\* With a rule-following relay, the person is never locked out unless a
\* proposal stayed pending and held with the person taking no action.
Locked ==
    ~(Hd.st.rk \in PersonKeys \/ (Hd.st.rprev.conf # 0 /\ Hd.st.rprev.key \in PersonKeys))
NeverLockedOut ==
    ~Liar => (Locked => \E p \in Ids : ch[p].kind = "propose" /\ p \notin acted)

Safety ==
    /\ PreviousKeyHonoured /\ FinalOnlyAfterReports /\ PendingWaits
    /\ PuppetNeverConfirms /\ RecoveryCancels /\ NeverLockedOut

\* Witnesses, expected to fail.
NeverConfirmed == ~\E i \in Ids : ch[i].kind = "confirm"
NeverFinal == ~\E i \in Ids : ch[i].kind = "final"
NeverPrevRefound ==
    ~\E d \in Honest : \E i \in acc[d] :
        ch[i].kind = "refound" /\ ch[i].arg # St(i - 1).rk
=============================================================================
