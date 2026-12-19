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
 * holds a recovery key the person made. The thief proposes its own key KT
 * and signs with every key it made current: once KT is current it co-signs
 * an immediate change to KT2, and it signs re-foundings that drop P with KT
 * and, once KT2 is current, with KT2 (keeping the key, or naming KT2).
 *
 * Kinds: propose (a members-only recovery_set, valid only while nothing is
 * pending or held), confirm (by a member added before the proposal, appended
 * only once the relay's clock is `W` past the proposal's), cancel (any
 * member), final (any member, once every proposal-time member reported its
 * own wait over or `F` has passed since the confirmation), rset_now (a member
 * co-signed by the current recovery key; during a hold it keeps the held
 * previous key), refound (the current key, or the previous key while the
 * change is held; one with the current key that names a newer key keeps the
 * held previous key), add, and remove (which ends a pending change whose
 * proposer it removes).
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
 *   "second_pending_during_hold"
 *                           a proposal is valid whenever nothing is pending,
 *                           also while a confirmed change is held (the rule
 *                           before the guard)
 *   "newer_overwrites_prev" an immediate change, or a re-founding naming a
 *                           newer key, moves the key it replaces into the
 *                           hold, at the relay and on devices
 *   "no_cosig_check"        nobody checks an immediate change's co-signature
 *   "removed_stops_counting" a proposal-time member removed after the
 *                           proposal stops counting for the reports
 *   "stated_prev"           a device takes the held key a version states
 *                           instead of recomputing it from the chain
 *   "accepted_only"         a restriction, not a rule: the relay serves a
 *                           device only versions it accepts (traces A, B)
 *   "single_prev"           the round-five device rule: one previous key per
 *                           device, replaced by a later confirmation and
 *                           cleared by a final or a current-key re-founding,
 *                           with no time rule
 *   "refound_clears"        a re-founding with the current key clears the rows
 *   "confirm_replaces"      a later confirmation replaces the rows
 *   "no_order"              no order among held rows (ruling 82)
 *   "no_served_time"        no time rule (used by passing configurations too,
 *                           to show a property does not rest on it)
 *   "refuse_postdated"      a version served ahead of the device's clock plus
 *                           the bound is refused whole
 *   "no_handover"           a joining device gets no rows (the need)
 *   "handover_any"          a joining device takes every row handed
 * Tags that restrict the attacker or the person, for configurations that
 * say so (a restriction only removes runs, so a failure found under it is a
 * failure of the full model):
 *   "thief_changes_only"    the thief proposes, confirms, finals, adds, and
 *                           removes P, but signs no immediate change and no
 *                           re-founding
 *   "no_recompute"          a device does not recompute a re-founding signed
 *                           with a held row's key as the cancel when its
 *                           state shows no held change
 *   "no_late"               the end of a key served ahead of the clock does
 *                           not wait (the monotone check kept)
 *   "ahead_flipped"         the time rule's direction reversed
 *   "barred_rows"           the order bars only the keys of later rows
 *   "order_only"            the thief signs no immediate change and does not
 *                           remove P; the person only re-founds
 *)
EXTENDS Integers, FiniteSets, Sequences

CONSTANTS Liar, Mutant, W, F, MaxT, MaxV, Jumps, Puppets, Joiner

None == "none"
NoRp == [prop |-> 0, by |-> None, key |-> None, pmem |-> {}]
NoPrev == [key |-> None, conf |-> 0, mem |-> {}]
NoSeen == [p |-> 0, d |-> 0, r |-> 0]
Honest == IF Joiner THEN {"P", "N"} ELSE {"P"}
Thief == {"R"} \cup Puppets
Devs == Honest \cup Thief
PersonKeys == {"K0", "K1"}
MaxOff == 2
\* The times a lying relay records: every time up to MaxT, so that the gaps
\* the checks compare (W after a proposal, F after a confirmation, the
\* device's clock plus the skew bound) can each be met or missed.
\* Configurations set MaxT at least W + F + 1.
LieTimes == 0..MaxT
\* The times it reports: the extremes. A reported time enters only a
\* device's count, as min(wall clock, reported) elapsed since first sight,
\* and every property is worse for the device the larger that count is: 0
\* at first sight and MaxT + W later give the largest (the wall clock's), and
\* any time in between gives a count between the two.
ReportTimes == {0, MaxT + W}

StartSt == [mem |-> {"R", "P"}, added |-> [d \in Devs |-> 0], rk |-> "K0",
            rp |-> NoRp, rprev |-> NoPrev, cnt |-> 0]
StartV == [kind |-> "start", sg |-> None, arg |-> None, co |-> None, nk |-> None,
            at |-> 0, st |-> StartSt]

VARIABLES
    ch,       \* the relay's chain of versions (index 1 is the start)
    T,        \* true time
    pos,      \* the index of each uncompromised device's head
    acc,      \* indices each uncompromised device accepted
    stopped,  \* uncompromised devices showing a split
    off,      \* each uncompromised device's wall clock less true time
    rrep,     \* the relay time last reported to each uncompromised device
    seen,     \* first sight of the latest proposal: NoSeen or [p, d, r]
    prevs,    \* the previous key each uncompromised device keeps for its count
    rw,       \* the confirmation each uncompromised device reported its wait over for
    acted,    \* proposals pending or held when the person acted
    lastPrev, \* the relay's first held change, kept after it is final
    prevRefused, \* the relay refused that change's previous key before it was final
    sight0,   \* true time of each device's first sight of the first proposal, or -1
    accAt,    \* the time each uncompromised device was served for each index it accepted
    allRows,  \* every held row each device ever entered (a history variable)
    barred,   \* keys each device refuses to re-found with, by the order
    late,     \* previous keys whose end d received ahead of its clock: [key, at]
    ahead,    \* finals and removals each device accepted served ahead of its clock, by AheadSpec (history)
    out,      \* uncompromised devices that have not joined yet (N, with Joiner)
    handed    \* the rows N would take from an uncompromised adder (a history variable)

vars == <<ch, T, pos, acc, stopped, off, rrep, seen, prevs, rw, acted,
          lastPrev, prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

Len1 == Len(ch)
Ids == 1..Len1
Hd == ch[Len1]
St(i) == ch[i].st
DevSt(d) == St(pos[d])

\* The head d held just before it accepted index i: i - 1, except for a
\* re-founding a stopped device jumped to.
Before(d, i) ==
    LET js == {j \in acc[d] : j < i} IN CHOOSE j \in js : \A k \in js : k <= j

Max2(a, b) == IF a >= b THEN a ELSE b
Min2(a, b) == IF a <= b THEN a ELSE b

\* ------------------------------------------------------------------------
\* The effect of a version on the state it extends.

Effect(st, k, s, a, n, i) ==
    CASE k = "propose" ->
           [st EXCEPT !.rp = [prop |-> i, by |-> s, key |-> a, pmem |-> st.mem]]
      [] k = "confirm" ->
           [st EXCEPT !.rk = st.rp.key, !.rp = NoRp,
                      !.rprev = [key |-> st.rk, conf |-> i, mem |-> st.rp.pmem]]
      [] k = "cancel" -> [st EXCEPT !.rp = NoRp]
      [] k = "final" -> [st EXCEPT !.rprev = NoPrev]
      [] k = "rset_now" ->
           [st EXCEPT !.rk = a, !.rp = NoRp,
                      !.rprev = IF "newer_overwrites_prev" \in Mutant /\ @.conf # 0
                                THEN [@ EXCEPT !.key = st.rk] ELSE @]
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
                           !.rk = IF n # None THEN n ELSE @,
                           !.rprev = IF n # None /\ "newer_overwrites_prev" \in Mutant
                                        /\ @.conf # 0
                                     THEN [@ EXCEPT !.key = st.rk] ELSE @,
                           !.rp = IF "no_cancel_on_refound" \in Mutant THEN @ ELSE NoRp]
      [] OTHER -> st

\* Every uncompromised proposal-time member reported the confirmation's wait over.
\* A member removed after the proposal sends no head, so it counts as not
\* reported: such a change becomes final only after F.
AllReported(c, st) ==
    \A m \in st.rprev.mem \cap Honest
             \cap (IF "removed_stops_counting" \in Mutant THEN st.mem ELSE Devs) :
        rw[m] = c

\* The relay's check of a refound signed with key a.
RelayKeyOK(st, a) ==
    \/ a = st.rk
    \/ st.rprev.conf # 0 /\ a = st.rprev.key /\ "relay_drops_prev" \notin Mutant

\* The checks of a version x at index i on state st, at time now (the
\* relay's own, or the served time a device reads), where refAt is the
\* time of the version x names (a confirmation's proposal, a final's
\* confirmation): the relay's record, or the time the device was served.
Valid(st, x, now, refAt) ==
    LET k == x.kind IN
    CASE k = "propose" ->
           /\ x.sg \in st.mem /\ st.rp.prop = 0
           /\ ("second_pending_during_hold" \in Mutant \/ st.rprev.conf = 0)
      [] k = "confirm" ->
           /\ x.sg \in st.mem
           /\ st.rp.prop # 0 /\ st.rp.prop = x.arg
           /\ ("confirm_any" \in Mutant \/ st.added[x.sg] < x.arg)
           /\ ("no_wait" \in Mutant \/ now >= refAt + W)
      [] k = "cancel" -> x.sg \in st.mem /\ st.rp.prop # 0 /\ st.rp.prop = x.arg
      [] k = "final" ->
           /\ x.sg \in st.mem
           /\ st.rprev.conf # 0 /\ st.rprev.conf = x.arg
           /\ ("final_early" \in Mutant \/ AllReported(x.arg, st)
               \/ now >= refAt + F)
      [] k = "rset_now" -> x.sg \in st.mem /\ ("no_cosig_check" \in Mutant \/ x.co = st.rk)
      [] k = "refound" -> RelayKeyOK(st, x.arg)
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

\* ------------------------------------------------------------------------
\* P's count and hold.

\* d's elapsed count since a sight s (a record with fields d and r).
ElapsedOf(d, s) ==
    LET wall == Max2(T + off[d] - s.d, 0)
        rel == rrep[d] - s.r
    IN CASE "relay_time_only" \in Mutant -> rel
         [] "dnow_only" \in Mutant -> wall
         [] OTHER -> Min2(wall, rel)

\* The count since d's first sight of the latest proposal.
Elapsed(d) == IF seen[d].p = 0 THEN 0 ELSE ElapsedOf(d, seen[d])

\* `prevs[d]` is the set of previous keys d holds, each a record
\* [key, conf, d, r] with the sight its own count runs from. The rule
\* (ruling 76): a key stays while its own count runs; no later proposal,
\* confirmation, final, or re-founding with another key removes it; only
\* its own count's end, or the cancel (a re-founding signed with that key),
\* does. Under "single_prev" (the rule before) d keeps one previous key,
\* which the next confirmation replaces and any re-founding stating no held
\* change clears, counted from its sight of the latest proposal.
Old == "single_prev" \in Mutant

OldPrevKey(d) ==
    IF prevs[d] # {} THEN (CHOOSE r \in prevs[d] : TRUE).key
    ELSE IF DevSt(d).rprev.conf # 0 THEN DevSt(d).rprev.key ELSE None

OldHeld(d) ==
    \/ DevSt(d).rprev.conf # 0
    \/ prevs[d] # {} /\ Elapsed(d) < W

\* The keys d honours as previous: the chain's held key until the final,
\* and every key whose own count on d is running.
\* Ruling 81 as worded by ruling 83 (a): a version ending the chain's
\* previous key (a final, say) served later than d's clock plus the bound
\* is applied at once, but d still honours that key until its clock reaches
\* the served time less the bound.
Skew == MaxOff
\* "Ahead" in the design's words, for the properties only, independent of
\* the rule's Ahead: a served time more than the skew bound (the largest
\* clock offset) past the device's clock c.
AheadSpec(c, a) == a - MaxOff > c

Ahead(d, a) ==
    IF "ahead_flipped" \in Mutant THEN a < T + off[d] - Skew
    ELSE a > T + off[d] + Skew

HeldKeys(d) ==
    (IF DevSt(d).rprev.conf # 0 THEN {DevSt(d).rprev.key} ELSE {})
    \cup {r.key : r \in {r \in prevs[d] : ElapsedOf(d, r) < W}}
    \cup {e.key : e \in {e \in late[d] : Ahead(d, e.at)}}

\* d accepts a refound signed with key a.
DevKeyOK(d, a) ==
    /\ \/ a = DevSt(d).rk
       \/ IF Old THEN OldHeld(d) /\ a = OldPrevKey(d) ELSE a \in HeldKeys(d)
    \* The order (ruling 82): after a cancel with a held key, no key current
    \* at or after that key's confirmation (a later row's key, or one a later
    \* change made current) re-founds on d.
    /\ (Old \/ "no_order" \in Mutant \/ a \notin barred[d])

\* A re-founding signed with key a that cancels the change: the recovery
\* key becomes a, and no change is pending or held.
Cancelled(st, s, a) ==
    [st EXCEPT !.mem = s, !.rk = a, !.rprev = NoPrev, !.rp = NoRp, !.cnt = @ + 1]

\* The recovery fields d recomputes. A re-founding signed with a key d holds
\* in a row is a cancel on d even when the chain no longer records the
\* change as held (after a final served before d's own count ended).
DevEffect(d, st, k, s, a, n, i) ==
    IF k = "refound" /\ ~Old /\ "no_recompute" \notin Mutant
       /\ a # st.rk /\ a \in HeldKeys(d)
    THEN Cancelled(st, s, a)
    ELSE Effect(st, k, s, a, n, i)

\* The skew bound: a device refuses a version served with a time later than
\* its own clock plus this.

\* Rulings 76 (c), 81 and 83 (a): a served time below the one d accepted
\* before is invalid; nothing else about time refuses a version. Verification
\* and the chain state use every version at once; only what would end a key
\* or a wait d honours waits for d's clock (Ahead, HeldKeys, Report).
\* "no_served_time" removes the whole time rule; configurations of the
\* passing rule use it to show PreviousKeyHonoured does not rest on it.
NoTimeRule == Old \/ "no_served_time" \in Mutant

TimeOK(d, a) == NoTimeRule \/ a >= accAt[d][pos[d]]

\* With the time rule off (the old rule, or "no_served_time"), a served time
\* is read only by Valid: a proposal's as the start of the wait, a
\* confirmation's as its own time and as the start of F, a final's as its
\* own time. Validity grows as a version's own time grows and as the time it
\* refers to falls, so these choices give every combination of valid and
\* invalid that 0..MaxT gives (MaxT >= W + F): a proposal at 0; a
\* confirmation at 0 (invalid) or W (valid, the earliest start of F); a final
\* at 0 or MaxT (valid when its confirmation was at W). Other versions' times
\* are never read, and are 0. The reduction is exact for every property
\* that does not read the served times themselves.
LieTimesFor(kind) ==
    IF ~NoTimeRule THEN LieTimes
    ELSE CASE kind = "confirm" -> {0, W}
           [] kind = "final" -> {0, MaxT}
           [] OTHER -> {0}

\* The mutant "refuse_postdated" refuses a whole version served ahead of
\* d's clock plus the bound, removals included.
Due(d, a) == "refuse_postdated" \notin Mutant \/ ~Ahead(d, a)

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
    /\ prevs = [d \in Honest |-> {}]
    /\ rw = [d \in Honest |-> 0]
    /\ acted = {}
    /\ lastPrev = NoPrev
    /\ prevRefused = FALSE
    /\ sight0 = [d \in Honest |-> -1]
    /\ accAt = [d \in Honest |-> [i \in 1..MaxV |-> IF i = 1 THEN 0 ELSE -1]]
    /\ allRows = [d \in Honest |-> {}]
    /\ barred = [d \in Honest |-> {}]
    /\ late = [d \in Honest |-> {}]
    /\ ahead = [d \in Honest |-> {}]
    /\ out = IF Joiner THEN {"N"} ELSE {}
    /\ handed = {}

Tick ==
    /\ T < MaxT
    /\ T' = T + 1
    /\ UNCHANGED <<ch, pos, acc, stopped, off, rrep, seen, prevs, rw, acted,
                   lastPrev, prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

ClockBack(d) ==
    /\ d \notin out
    /\ off[d] > -MaxOff
    /\ off' = [off EXCEPT ![d] = @ - 1]
    /\ UNCHANGED <<ch, T, pos, acc, stopped, rrep, seen, prevs, rw, acted,
                   lastPrev, prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

ClockJump(d) ==
    /\ d \notin out
    /\ Jumps /\ ~Liar
    /\ off[d] < MaxOff
    /\ off' = [off EXCEPT ![d] = MaxOff]
    /\ UNCHANGED <<ch, T, pos, acc, stopped, rrep, seen, prevs, rw, acted,
                   lastPrev, prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

\* OfferL requires Room. Test it before enumerating signatures, too.
\* A refused re-founding on an honest relay can still act at the bound.
Room == Len1 < MaxV

\* The relay receives version x: a rule-following relay appends it at time T
\* if it is valid at its head; a lying relay appends it with any `at`.
\* The recovery fields a version states. The thief's confirmations and
\* re-foundings, which only a lying relay appends unchecked, may state a held
\* key other than the one the chain gives (none, or the thief's own); every
\* device recomputes them. A device takes a held key from these two kinds
\* only, so a lie on another kind only stops the device.
Stated(eff, kind, lies) ==
    IF lies /\ kind \in {"confirm", "refound"} /\ eff.rprev.conf # 0
    THEN {eff, [eff EXCEPT !.rprev = NoPrev], [eff EXCEPT !.rprev.key = "KT"]}
    ELSE {eff}

OfferL(x, lies) ==
    /\ Room
    /\ IF Liar
       THEN /\ Formed(Hd.st, x)
            /\ \E sst \in Stated(Effect(Hd.st, x.kind, x.sg, x.arg, x.nk, Len1 + 1), x.kind, lies)
                          \cup (IF lies /\ x.kind = "refound" /\ x.arg # Hd.st.rk
                                THEN {Cancelled(Hd.st, x.sg, x.arg)} ELSE {}) :
                 ch' = Append(ch, [x EXCEPT !.at = 0, !.st = sst])
       ELSE /\ Valid(Hd.st, x, T, IF x.kind \in {"confirm", "final"} THEN ch[x.arg].at ELSE 0)
            /\ ch' = Append(ch, [x EXCEPT !.at = T,
                                 !.st = Effect(Hd.st, x.kind, x.sg, x.arg, x.nk, Len1 + 1)])
    /\ lastPrev' = IF x.kind = "confirm" /\ ~Liar /\ lastPrev.conf = 0
                   THEN [key |-> Hd.st.rk, conf |-> Len1 + 1, mem |-> Hd.st.rp.pmem]
                   ELSE lastPrev

Offer(x) == OfferL(x, FALSE)

Mk(k, s, a) == [kind |-> k, sg |-> s, arg |-> a, co |-> None, nk |-> None,
                 at |-> 0, st |-> StartSt]

\* Key a was the current recovery key at some version of the chain.
EverCurrent(a) == \E i \in Ids : St(i).rk = a

\* The thief signs with any member key it holds. A rule-following relay
\* appends only what is valid; a lying relay appends anything, and devices
\* check.
ThiefSign ==
    /\ Room
    /\ \/ \E s \in Thief :
         LET st == Hd.st IN
         /\ s \in st.mem
         /\ \/ OfferL(Mk("propose", s, "KT"), TRUE)
            \/ \E p \in Ids : ch[p].kind = "propose" /\ OfferL(Mk("confirm", s, p), TRUE)
            \/ \E c \in Ids : ch[c].kind = "confirm" /\ OfferL(Mk("final", s, c), TRUE)
            \/ \E x \in Puppets : OfferL(Mk("add", s, x), TRUE)
            \/ Joiner /\ st.added["N"] = 0 /\ OfferL(Mk("add", s, "N"), TRUE)
            \/ "order_only" \notin Mutant /\ OfferL(Mk("remove", s, "P"), TRUE)
            \* With a key it made current (KT once confirmed, KT2 once it
            \* replaced KT): an immediate change to KT2 co-signed with KT, and
            \* (below) a re-founding. Before a key
            \* was current at some version, no device and no relay accepts a
            \* signature with it (each checks the key against its own state,
            \* which is a state of the chain), so those attempts are not
            \* explored; a lying relay has other ways to stop a device.
            \/ /\ "thief_changes_only" \notin Mutant /\ "order_only" \notin Mutant
               /\ (EverCurrent("KT") \/ "no_cosig_check" \in Mutant)
               /\ OfferL([Mk("rset_now", s, "KT2") EXCEPT !.co = "KT"], TRUE)
       \/ \* A re-founding needs no member device (ruling 79): it names the
          \* thief's devices that were ever members, with or without P.
          LET ever == {t \in Thief : \E i \in Ids : t \in St(i).mem} IN
          \E a \in {"KT", "KT2"}, n \in {None, "KT2"}, keep \in {ever, ever \cup (Honest \ out)} :
              /\ "thief_changes_only" \notin Mutant /\ EverCurrent(a)
              /\ OfferL([Mk("refound", keep, a) EXCEPT !.nk = n], TRUE)
    /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevs, rw, acted,
                   prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

\* A version after proposal p that ends it before any confirmation.
Ends(j, p) ==
    \/ ch[j].kind = "cancel" /\ ch[j].arg = p
    \/ ch[j].kind \in {"refound", "rset_now"}
    \/ ch[j].kind = "remove" /\ ch[j].arg = ch[p].sg

\* Proposal p is open by the relay's records: pending, or confirmed and not
\* final (no final version, no re-founding with its previous key, not every
\* proposal-time member reported, and less than F since the confirmation),
\* whether or not a later change replaced it in the head's state.
OpenRec(p) ==
    LET cs == {c \in Ids : ch[c].kind = "confirm" /\ ch[c].arg = p} IN
    IF cs = {} THEN ~\E j \in Ids : j > p /\ Ends(j, p)
    ELSE \A c \in cs :
           /\ ~\E j \in Ids : j > c /\
                 \/ ch[j].kind = "final" /\ ch[j].arg = c
                 \/ ch[j].kind = "refound" /\ ch[j].arg = St(c).rprev.key
           /\ ~(\A m \in St(c).rprev.mem \cap Honest : rw[m] = c)
           /\ T < ch[c].at + F

\* What is open when the person acts.
Open == {p \in Ids : ch[p].kind = "propose" /\ OpenRec(p)}

\* The person cancels from P, which shows the pending change.
PersonCancel(d) ==
    /\ Room
    /\ "order_only" \notin Mutant
    /\ d \notin out
    /\ ~stopped[d]
    /\ d \in Hd.st.mem
    /\ DevSt(d).rp.prop # 0
    /\ Offer(Mk("cancel", d, DevSt(d).rp.prop))
    /\ acted' = acted \cup Open
    /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevs, rw, prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

\* The person replaces the recovery key at once, co-signing with it on P.
PersonRsetNow(d) ==
    /\ Room
    /\ "order_only" \notin Mutant
    /\ d \notin out
    /\ ~stopped[d]
    /\ d \in Hd.st.mem
    /\ DevSt(d).rk = "K0"
    /\ Hd.st.rk = "K0"
    /\ Offer([Mk("rset_now", d, "K1") EXCEPT !.co = "K0"])
    /\ acted' = acted \cup Open
    /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevs, rw, prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

\* The person removes R from P. It ends a pending change R proposed; it does
\* not count as acting on a held one (ruling 79: during a hold only the
\* previous-key re-founding ends the proposer's power), and the cascade to
\* R's puppets is GroupChain's.
PersonRemove(d) ==
    /\ Room
    /\ "order_only" \notin Mutant
    /\ d \notin out
    /\ ~stopped[d]
    /\ d \in Hd.st.mem
    /\ "R" \in DevSt(d).mem
    /\ Offer(Mk("remove", d, "R"))
    /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevs, rw, acted,
                   prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

\* The person re-founds with a recovery key it holds, needing no bearer.
\* The recovery key the person holds: K0, or K1 once it replaced K0 with it.
PersonHolds ==
    IF \E j \in Ids : ch[j].kind = "rset_now" /\ ch[j].sg \in Honest THEN {"K1"} ELSE {"K0"}

\* The recovery fields the person's client states for its re-founding
\* with key a at the relay's head: a cancel when a is not the current key.
PersonStated(keep, a) ==
    IF a # Hd.st.rk /\ ~Old
    THEN Cancelled(Hd.st, keep, a)
    ELSE Effect(Hd.st, "refound", keep, a, None, Len1 + 1)

\* The person names the devices that stay (carried in the version's `sg`
\* field): P alone, or P and R when it does not know R is stolen.
PersonRefound ==
    (IF Liar THEN Room ELSE TRUE) /\
    \E a \in PersonHolds, keep \in {Honest \ out, (Honest \ out) \cup {"R"}} :
        \* A refused attempt needs no room on the chain; the lying relay
        \* refuses nothing, so it needs room.
        /\ IF Room THEN TRUE ELSE ~Liar /\ ~RelayKeyOK(Hd.st, a)
        /\ acted' = acted \cup Open
        /\ LET x == Mk("refound", keep, a)
               ok == RelayKeyOK(Hd.st, a)
           IN IF Liar
              \* The person's client states a cancel when it signs with a
              \* key that is not the current one.
              THEN /\ ch' = Append(ch, [x EXCEPT !.at = 0, !.st = PersonStated(keep, a)])
                   /\ UNCHANGED prevRefused
              ELSE IF ok
              THEN /\ ch' = Append(ch, [x EXCEPT !.at = T,
                                        !.st = Effect(Hd.st, "refound", keep, a, None, Len1 + 1)])
                   /\ UNCHANGED prevRefused
              ELSE /\ UNCHANGED ch
                   \* Refused although the key is the previous one of a change
                   \* that is not final by the relay's own records.
                   /\ prevRefused' = (prevRefused \/
                        (/\ lastPrev.conf # 0 /\ a = lastPrev.key
                         /\ ~(\A m \in lastPrev.mem \cap Honest : rw[m] = lastPrev.conf)
                         /\ T < ch[lastPrev.conf].at + F))
        /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevs, rw, lastPrev, sight0, accAt, allRows, barred, late, ahead, out, handed>>

\* The first proposal on the chain, and the recovery key at its parent: the
\* person's key the hold is for. The chain only grows, so `pk0` is a history
\* variable read from it.
FirstP == IF \E i \in Ids : ch[i].kind = "propose"
          THEN CHOOSE i \in Ids : ch[i].kind = "propose" /\ \A j \in Ids : ch[j].kind = "propose" => i <= j
          ELSE 0
pk0 == IF FirstP = 0 THEN None ELSE St(FirstP - 1).rk

\* d accepts version x at index i served with time a: the recovery fields it
\* states equal d's recomputation from its own state, the served time does
\* not run backwards, and the version is valid on d's state (a re-founding:
\* a higher count and a key d honours). Fetch takes a version exactly when
\* this holds; PreviousKeyHonoured reads it for the person's re-founding.
Accepts(d, x, i, a) ==
    LET st == DevSt(d)
        eff == DevEffect(d, st, x.kind, x.sg, x.arg, x.nk, i)
        recOK == IF "stated_prev" \in Mutant
                 THEN <<x.st.rk, x.st.rp>> = <<eff.rk, eff.rp>>
                 ELSE <<x.st.rk, x.st.rp, x.st.rprev>> = <<eff.rk, eff.rp, eff.rprev>>
    IN /\ TimeOK(d, a)
       /\ recOK
       /\ IF x.kind = "refound" THEN x.st.cnt > st.cnt /\ DevKeyOK(d, x.arg)
          ELSE Valid(st, x, a, IF x.kind \in {"confirm", "final"}
                               THEN accAt[d][x.arg] ELSE 0)

\* P fetches: the next version, or, while stopped, any later refound. A
\* rule-following relay serves only a device with a bearer, serves each
\* version with the time it recorded, and reports T; a lying relay serves
\* anyone, serves any time, and reports any time. The lying relay's served
\* time is chosen when P fetches rather than when the version is appended:
\* every run in which the relay fixed it at append is a run here (P, the one
\* uncompromised device, is served one time per acceptance), so this is a
\* sound over-approximation, and the chain need not carry the time.
\* Pick eligible versions before enumerating report and served times.
\* Fetch checks that d still has at least one version ahead.
Fetchable(d) ==
    IF stopped[d] THEN {i \in (pos[d] + 1)..Len1 : ch[i].kind = "refound"}
    ELSE {pos[d] + 1}

\* TLC enumerates the branches of a disjunction in an action. Each
\* permission below is one Boolean guard, even if both reasons hold.
CanServe(d) == IF Liar THEN TRUE ELSE d \in Hd.st.mem

Fetch(d) ==
    d \notin out /\ CanServe(d) /\ pos[d] < Len1 /\
    \E i \in Fetchable(d), r \in (IF Liar THEN ReportTimes ELSE {T}) :
    \E a \in (IF Liar THEN LieTimesFor(ch[i].kind) ELSE {ch[i].at}) :
        LET x == ch[i]
            st == DevSt(d)
            isRef == x.kind = "refound"
            ok == Accepts(d, x, i, a)
            \* A proposal-time member's first sight of the proposal.
            p == IF x.kind = "propose" THEN i
                 ELSE IF x.kind = "confirm" THEN x.arg ELSE 0
            pm == IF x.kind = "propose" THEN st.mem
                  ELSE IF x.kind = "confirm" /\ st.rp.prop # 0 THEN st.rp.pmem ELSE {}
            first == p # 0 /\ d \in pm /\ (seen[d].p = 0 \/ seen[d].p # p)
        IN
        \* A restriction for round five's counterexamples (traces A and B):
        \* the relay serves a device only versions it accepts, so no device
        \* stops.
        /\ IF "accepted_only" \in Mutant THEN ok ELSE TRUE
        /\ Due(d, a)
        /\ rrep' = [rrep EXCEPT ![d] = r]
        /\ IF ok
           THEN /\ pos' = [pos EXCEPT ![d] = i]
                /\ accAt' = [accAt EXCEPT ![d][i] = a]
                /\ acc' = [acc EXCEPT ![d] = @ \cup {i}]
                /\ stopped' = [stopped EXCEPT ![d] = FALSE]
                /\ seen' = [seen EXCEPT ![d] =
                              IF first THEN [p |-> p, d |-> T + off[d], r |-> r]
                              ELSE IF isRef /\ x.st.rprev.conf = 0 THEN NoSeen
                              ELSE @]
                /\ prevs' = [prevs EXCEPT ![d] =
                              LET sg == IF first THEN [d |-> T + off[d], r |-> r] ELSE seen[d]
                                  rec == [key |-> x.st.rprev.key, conf |-> i,
                                          d |-> sg.d, r |-> sg.r]
                              IN
                              IF x.kind = "confirm" /\ d \in pm
                              THEN IF Old \/ "confirm_replaces" \in Mutant THEN {rec}
                                   ELSE @ \cup {rec}
                              ELSE IF "newer_overwrites_prev" \in Mutant /\ @ # {}
                                      /\ (x.kind = "rset_now" \/ (isRef /\ x.nk # None))
                              THEN {[q EXCEPT !.key = st.rk] : q \in @}
                              ELSE IF isRef /\ Old /\ x.st.rprev.conf = 0 THEN {}
                              ELSE IF isRef /\ "refound_clears" \in Mutant /\ x.arg = st.rk
                              THEN {}
                              \* The cancel: a re-founding signed with a held key.
                              ELSE IF isRef /\ ~Old /\ x.arg # st.rk
                              THEN {q \in @ : q.key # x.arg}
                              ELSE @]
                /\ ahead' = [ahead EXCEPT ![d] = IF AheadSpec(T + off[d], a) /\ x.kind \in {"remove", "final"} THEN @ \cup {i} ELSE @]
                /\ late' = [late EXCEPT ![d] =
                              IF ~NoTimeRule /\ "no_late" \notin Mutant
                                 /\ Ahead(d, a) /\ st.rprev.conf # 0
                                 /\ x.st.rprev.conf = 0
                              THEN @ \cup {[key |-> st.rprev.key, at |-> a]}
                              ELSE @]
                /\ allRows' = [allRows EXCEPT ![d] =
                              IF x.kind = "confirm" /\ d \in pm
                              THEN LET sg == IF first THEN [d |-> T + off[d], r |-> r] ELSE seen[d]
                                   IN @ \cup {[key |-> x.st.rprev.key, conf |-> i,
                                                d |-> sg.d, r |-> sg.r]}
                              ELSE @]
                /\ barred' = [barred EXCEPT ![d] =
                              IF isRef /\ x.arg # st.rk /\ \E q \in prevs[d] : q.key = x.arg
                              THEN LET c == CHOOSE c \in {q.conf : q \in {q \in prevs[d] : q.key = x.arg}} :
                                              \A q \in prevs[d] : q.key = x.arg => c <= q.conf
                                   \* Every key current on d at or after row c's confirmation.
                                   \* The mutant "barred_rows" bars only the keys of the rows
                                   \* confirmed after row c.
                                   IN @ \cup (IF "barred_rows" \in Mutant
                                             THEN {q.key : q \in {q \in prevs[d] : q.conf > c}} \ {x.arg}
                                             ELSE {St(m).rk : m \in {m \in acc[d] : m >= c}} \ {x.arg})
                              ELSE @]
                /\ sight0' = [sight0 EXCEPT ![d] =
                              IF @ < 0 /\ p # 0 /\ p = FirstP /\ d \in pm THEN T ELSE @]
           ELSE /\ stopped' = [stopped EXCEPT ![d] = TRUE]
                /\ UNCHANGED <<pos, acc, seen, prevs, sight0, accAt, allRows, barred, late, ahead, out, handed>>
        /\ UNCHANGED <<ch, T, off, rw, acted, lastPrev, prevRefused, out, handed>>

\* P reports, in the head it carries, that its own wait is over.
Report(d) ==
    /\ d \notin out
    \* A rule-following relay takes heads from members only.
    /\ CanServe(d)
    /\ seen[d].p # 0
    /\ DevSt(d).rprev.conf # 0
    /\ d \in DevSt(d).rprev.mem
    /\ IF Old THEN Elapsed(d) >= W
       ELSE \E q \in prevs[d] : q.conf = DevSt(d).rprev.conf /\ ElapsedOf(d, q) >= W
    \* Setting rw waits for d's clock to reach the confirmation's served
    \* time less the bound (ruling 83 a).
    /\ IF NoTimeRule THEN TRUE ELSE T + off[d] >= accAt[d][DevSt(d).rprev.conf] - Skew
    /\ rw[d] # DevSt(d).rprev.conf
    /\ rw' = [rw EXCEPT ![d] = DevSt(d).rprev.conf]
    /\ UNCHANGED <<ch, T, pos, acc, stopped, off, rrep, seen, prevs, acted,
                   lastPrev, prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

\* ------------------------------------------------------------------------
\* The join of N (ruling 83 h). With `Joiner`, P or the thief's device
\* adds N; N joins at P's head, reading the chain as P did (the same served
\* times; a restriction of the lying relay, stated in sync-models.md), and its
\* adder hands it held rows with the days left. N takes a row only for a
\* key the chain shows as the previous key of that row's confirmation, with
\* no re-founding after it signed by that key or by an earlier row's key,
\* and counts at most the days left from receipt. The thief, as adder,
\* hands any one row it likes, with a full count. "no_handover" (the need)
\* hands nothing; "handover_any" (a mutant) takes every row handed.

PersonAdd ==
    /\ Joiner /\ ~stopped["P"]
    /\ "P" \in Hd.st.mem /\ Hd.st.added["N"] = 0
    /\ Offer(Mk("add", "P", "N"))
    /\ UNCHANGED <<T, pos, acc, stopped, off, rrep, seen, prevs, rw, acted,
                   prevRefused, sight0, accAt, allRows, barred, late, ahead, out, handed>>

\* A row the chain N takes shows: its confirmation is a version N accepts
\* (the adder's accepted versions, which N verifies the same way) stating
\* the key, and no accepted re-founding after it cancels or ends it.
ShownRow(q, i, A) ==
    /\ q.conf \in A /\ q.conf <= i /\ ch[q.conf].kind = "confirm"
    /\ St(q.conf).rprev.key = q.key
    /\ ~\E j \in A :
          /\ q.conf < j /\ j <= i
          /\ ch[j].kind = "refound"
          /\ ch[j].arg \in {q.key} \cup {St(c).rprev.key :
                                          c \in {c \in A : c < q.conf /\ ch[c].kind = "confirm"}}

\* A row as N holds it: the same key and confirmation, with e of its count
\* already elapsed.
RowAt(key, conf, e) ==
    [key |-> key, conf |-> conf, d |-> T + off["N"] - e, r |-> rrep["N"] - e]

Join ==
    /\ "N" \in out /\ ~stopped["P"]
    /\ LET h == pos["P"] IN
       \E i \in acc["P"] :
         /\ ch[i].kind = "add" /\ ch[i].arg = "N" /\ "N" \in St(h).mem
         /\ LET fromP == {RowAt(q.key, q.conf, ElapsedOf("P", q)) :
                            q \in {q \in prevs["P"] : ElapsedOf("P", q) < W}}
                rule(S) == IF "handover_any" \in Mutant THEN S
                           ELSE {q \in S : ShownRow(q, h, acc["P"])}
            IN \E given \in (IF ch[i].sg = "P" THEN {fromP}
                             ELSE {{}} \cup {{RowAt(k, c, 0)} :
                                    k \in {"K0", "KT", "KT2"}, c \in 1..h}) :
                 LET taken == IF "no_handover" \in Mutant THEN {} ELSE rule(given) IN
                 /\ out' = out \ {"N"}
                 /\ pos' = [pos EXCEPT !["N"] = h]
                 /\ acc' = [acc EXCEPT !["N"] = acc["P"]]
                 /\ accAt' = [accAt EXCEPT !["N"] = accAt["P"]]
                 /\ late' = [late EXCEPT !["N"] = late["P"]]
                 /\ prevs' = [prevs EXCEPT !["N"] = taken]
                 /\ allRows' = [allRows EXCEPT !["N"] = taken]
                 /\ handed' = IF ch[i].sg = "P" THEN fromP ELSE {}
    /\ UNCHANGED <<ch, T, stopped, off, rrep, seen, rw, acted, lastPrev, prevRefused,
                   sight0, barred, ahead>>

Next ==
    \/ Tick
    \/ ThiefSign
    \/ PersonRefound
    \/ PersonAdd
    \/ Join
    \/ \E d \in Honest :
         \/ ClockBack(d) \/ ClockJump(d) \/ Fetch(d) \/ Report(d)
         \/ PersonCancel(d) \/ PersonRsetNow(d) \/ PersonRemove(d)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* A version by the person: a cancel or immediate change from P, or a
\* re-founding with a key the person made.
PersonVer(j) ==
    \/ ch[j].kind \in {"cancel", "rset_now"} /\ ch[j].sg \in Honest
    \/ ch[j].kind = "refound" /\ ch[j].arg \in PersonKeys

\* d would accept the person's re-founding with key a, naming the honest
\* devices, if the relay appended it now.
PersonAccepted(d, a) ==
    LET keep == Honest \ out
        x == [Mk("refound", keep, a) EXCEPT !.st = PersonStated(keep, a)]
    IN Accepts(d, x, Len1 + 1, IF Liar THEN accAt[d][pos[d]] ELSE T)

\* Stated over the person's key at the first proposal: every uncompromised
\* member at that proposal accepts (as a device; the relay is
\* FinalOnlyAfterReports) a re-founding with that key until true
\* time is W past its own first sight of the proposal, unless the person
\* acted there first, whatever the relay and the thief do (later proposals,
\* immediate changes, and re-foundings with the thief's key included).
PreviousKeyHonoured ==
    \A d \in Honest :
        (/\ sight0[d] >= 0 /\ T - sight0[d] < W /\ FirstP # 0
         /\ d \in St(FirstP).rp.pmem
         /\ ~\E j \in acc[d] : PersonVer(j))
            => /\ DevKeyOK(d, pk0)
               \* Acceptance of the re-founding itself, not only of its key:
               \* the person's version, built at the relay's head and served
               \* at d's current served time, passes every check of Fetch on
               \* d, at d's next position (d at the head) or as a stopped
               \* device.
               /\ (pos[d] = Len1 \/ stopped[d]) => PersonAccepted(d, pk0)

\* A rule-following relay accepts a refound with the previous key of the
\* first confirmed change until every proposal-time member reported or F has
\* passed since that confirmation, whatever was confirmed after it.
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
RecoveryCancels ==
    \A d \in Honest : \A i, j \in acc[d] :
        (ch[i].kind = "confirm" /\ j < i /\ j > ch[i].arg) => ~Ends(j, ch[i].arg)

\* Ruling 83 (h): N, joined with rows its uncompromised adder handed, honours
\* the person's key of each such row while the row's count runs, as P does,
\* unless N accepted a version by the person.
PreviousKeyHonouredJoined ==
    "N" \in Honest \ out =>
        \A q \in handed :
            (/\ q.key \in PersonKeys /\ ElapsedOf("N", q) < W
             /\ ~\E j \in acc["N"] : PersonVer(j))
                => /\ DevKeyOK("N", q.key)
                   /\ (pos["N"] = Len1 \/ stopped["N"]) => PersonAccepted("N", q.key)

\* Ruling 76: a held row stays on d while its own count runs, unless d
\* accepted a re-founding signed with its key after its confirmation.
HeldKeyKept ==
    \A d \in Honest : \A q \in allRows[d] :
        (/\ ElapsedOf(d, q) < W
         /\ ~\E j \in acc[d] : j > q.conf /\ ch[j].kind = "refound" /\ ch[j].arg = q.key)
            => q \in prevs[d]

\* Ruling 82: after d accepts a re-founding signed with a held key (the
\* cancel), it accepts none signed with a key current on it at or after
\* that key's confirmation (a later row's key, or one a later change made
\* current).
EarliestHeldWins ==
    \A d \in Honest : \A j, k \in acc[d] :
        (/\ j < k /\ ch[j].kind = "refound" /\ ch[k].kind = "refound"
         /\ ch[j].arg # St(Before(d, j)).rk
         /\ \E q \in allRows[d] : q.key = ch[j].arg /\ q.conf < j)
            => LET c == CHOOSE c \in {q.conf : q \in {q \in allRows[d] : q.key = ch[j].arg /\ q.conf < j}} :
                          \A q \in allRows[d] : (q.key = ch[j].arg /\ q.conf < j) => c <= q.conf
               IN ch[k].arg \notin ({St(m).rk : m \in {m \in acc[d] : c <= m /\ m < j}} \ {ch[j].arg})

\* The consequence the order is for: once d accepts the person's re-founding
\* with a held key (the cancel), d's recovery key stays the person's until
\* d accepts a later confirmation, which waited.
CancelHolds ==
    \A d \in Honest : \A j \in acc[d] :
        (/\ ch[j].kind = "refound" /\ ch[j].arg \in PersonKeys
         /\ ch[j].arg # St(Before(d, j)).rk)
            => \/ DevSt(d).rk \in PersonKeys
               \/ \E c \in acc[d] : c > j /\ ch[c].kind = "confirm"

\* Rulings 81 and 83 (a), a check that the mechanism is present: no version
\* d accepted was served earlier than the one it accepted before, and while
\* d's clock is behind the served time of a version that ended the chain's
\* previous key, d still honours that key (unless d re-founded since).
ServedTimeChecked ==
    \A d \in Honest :
        /\ \A i \in acc[d] \ {1} : accAt[d][i] >= accAt[d][Before(d, i)]
        /\ \A i \in acc[d] \ {1} :
              LET b == St(Before(d, i)) IN
              (/\ b.rprev.conf # 0 /\ St(i).rprev.conf = 0 /\ ch[i].kind # "refound"
               \* Ahead of d's clock when d accepted it, and still ahead: a
               \* key that had ended does not come back when the clock steps
               \* back.
               /\ i \in ahead[d] /\ AheadSpec(T + off[d], accAt[d][i])
               /\ ~\E j \in acc[d] : j > i /\ ch[j].kind = "refound")
                  => b.rprev.key \in HeldKeys(d) \cup {DevSt(d).rk}

\* Witness (reach): a device accepts the person's re-founding with a held
\* key while the state before it shows no held change: the cancel after a
\* final, recomputed by the device. Must fail.
NeverCancelAfterFinal ==
    ~\E d \in Honest : \E i \in acc[d] :
        LET b == St(Before(d, i)) IN
        /\ ch[i].kind = "refound" /\ ch[i].arg \in PersonKeys
        /\ ch[i].arg # b.rk /\ b.rprev.conf = 0

\* Ruling 81's reach check: a removal served ahead of d's clock is applied
\* at once. Expected to fail; with "refuse_postdated" it passes.
NeverPostdatedRemoval ==
    ~\E d \in Honest : \E i \in ahead[d] : ch[i].kind = "remove"

\* With a rule-following relay, the person is never locked out unless a
\* proposal stayed open by the relay's records (pending, or confirmed and not
\* final) with the person taking no action while it was.
Locked ==
    ~(Hd.st.rk \in PersonKeys \/ (Hd.st.rprev.conf # 0 /\ Hd.st.rprev.key \in PersonKeys))
NeverLockedOut ==
    ~Liar => (Locked => \E p \in Ids : ch[p].kind = "propose" /\ p \notin acted)

\* Every recovery kind a device accepted was signed by a device entitled to
\* it, at the head the device held before it: a proposal by a member while
\* nothing is pending or held; a confirmation by a member added before the proposal; a cancel or
\* final by a member; an immediate change by a member co-signed by the
\* current recovery key; a re-founding by the current key or the previous
\* key of a change confirmed before it (which a device honours while it
\* holds that change).
RecoverySignerEntitled ==
    \A d \in Honest : \A i \in acc[d] \ {1} :
        LET x == ch[i]
            pst == St(Before(d, i))
        IN CASE x.kind = "propose" ->
                  x.sg \in pst.mem /\ pst.rp.prop = 0 /\ pst.rprev.conf = 0
             [] x.kind = "confirm" -> x.sg \in pst.mem /\ pst.added[x.sg] < x.arg
             [] x.kind \in {"cancel", "final"} -> x.sg \in pst.mem
             [] x.kind = "rset_now" -> x.sg \in pst.mem /\ x.co = pst.rk
             [] x.kind = "refound" ->
                  \/ x.arg = pst.rk
                  \/ \E c \in acc[d] : c < i /\ ch[c].kind = "confirm" /\ x.arg = St(c).rprev.key
             [] OTHER -> TRUE

\* With no members-only change confirmed, the person's recovery key stays
\* current at the relay.
AlwaysRecoverable ==
    (~Liar /\ ~\E i \in Ids : ch[i].kind = "confirm") => Hd.st.rk \in PersonKeys

\* The recovery key changes, on every device, only by a re-founding, an
\* immediate change co-signed by the parent's key, or a confirmation by a
\* proposal-time member served at least W after the proposal.
RecoveryKeyKept ==
    \A d \in Honest : \A i \in acc[d] :
        (i > 1 /\ St(i).rk # St(Before(d, i)).rk) =>
            \/ ch[i].kind = "refound"
            \/ ch[i].kind = "rset_now" /\ ch[i].co = St(Before(d, i)).rk
            \/ /\ ch[i].kind = "confirm"
               /\ St(Before(d, i)).added[ch[i].sg] < ch[i].arg
               /\ accAt[d][i] >= accAt[d][ch[i].arg] + W

Safety ==
    /\ RecoveryKeyKept /\ PreviousKeyHonoured /\ FinalOnlyAfterReports /\ PendingWaits
    /\ PuppetNeverConfirms /\ RecoveryCancels /\ NeverLockedOut
    /\ RecoverySignerEntitled /\ AlwaysRecoverable

\* A split of one run into three jobs by cases over the append-only chain:
\* every behaviour either never appends a second version (kept by all three)
\* or appends one that is not a proposal (FirstOther) or is one (FirstPropose),
\* and in that half either never appends a third version (kept by both) or
\* appends one that is a confirmation (SecondConfirm) or is not (SecondOther).
\* The three configurations together check every behaviour the unsplit one does.
FirstPropose == Len(ch) < 2 \/ ch[2].kind = "propose"
FirstOther == Len(ch) < 2 \/ ch[2].kind # "propose"
SecondConfirm == Len(ch) < 3 \/ ch[3].kind = "confirm"
SecondOther == Len(ch) < 3 \/ ch[3].kind # "confirm"

\* A restriction for the order and for trace B under the time rule: the
\* first versions after the start are those attacks' shape, two changes
\* held: proposal, confirmation, final, proposal, confirmation. Everything
\* else (who signs, served times, clocks, fetches, reports, and every
\* version after the fifth) stays free.
\* The run for the order's second clause: two changes held, N added by the
\* thief between the second proposal and its confirmation, then the final,
\* and after them only re-foundings (the person's cancel, the thief's).
JoinOrderPrefix ==
    \A i \in 2..Len(ch) :
        IF i <= 8
        THEN ch[i].kind = <<"propose", "confirm", "final", "propose", "add", "confirm", "final">>[i - 1]
        ELSE ch[i].kind = "refound"

AttackShape == <<"propose", "confirm", "final", "propose", "confirm">>
AttackPrefix ==
    \A i \in 2..Len(ch) : i <= 6 => ch[i].kind = AttackShape[i - 1]

\* State constraints. PKHWindow keeps the states in which
\* PreviousKeyHonoured says anything: its premise needs true time less than
\* W past the device's first sight of the first proposal, and with W = 1
\* that is the tick of first sight; true time never falls, so every state
\* on a path to a violation is in the window, and checking it alone is
\* exact for that property. FrozenClocks fixes true time and the clock
\* offset at 0, for the configurations about which keys re-found (the order),
\* not about time.
PKHWindow == \A d \in Honest : sight0[d] < 0 \/ T = sight0[d]
FrozenClocks == T = 0 /\ \A d \in Honest : off[d] = 0

\* Witnesses, expected to fail.
NeverConfirmed == ~\E i \in Ids : ch[i].kind = "confirm"
NeverFinal == ~\E i \in Ids : ch[i].kind = "final"
NeverPrevRefound ==
    ~\E d \in Honest : \E i \in acc[d] :
        ch[i].kind = "refound" /\ ch[i].arg # St(i - 1).rk
\* W1: P stopped at a puppet's confirmation that states the true fields and
\* could be served on time, refused for the confirmer check alone.
NeverPuppetConfirmRefusedAlone ==
    ~\E d \in Honest :
        /\ stopped[d] /\ pos[d] < Len1
        /\ LET i == pos[d] + 1
               x == ch[i]
           IN /\ x.kind = "confirm" /\ x.sg \in Puppets
              /\ DevSt(d).rp.prop = x.arg
              /\ DevSt(d).added[x.sg] >= x.arg
              /\ x.st = Effect(DevSt(d), x.kind, x.sg, x.arg, x.nk, i)
              /\ \E a \in LieTimes : TimeOK(d, a) /\ a >= accAt[d][x.arg] + W

\* W2: P stopped at a second proposal appended during a hold.
NeverSecondProposalRefused ==
    ~\E d \in Honest :
        stopped[d] /\ pos[d] < Len1 /\ ch[pos[d] + 1].kind = "propose"
        /\ DevSt(d).rprev.conf # 0

\* W4 (ruling 67): a final after P's removal that followed a proposal.
NeverFinalAfterRemoval ==
    ~\E i, j, k \in Ids :
        /\ ch[i].kind = "propose" /\ j > i /\ ch[j].kind = "remove" /\ ch[j].arg = "P"
        /\ k > j /\ ch[k].kind = "final"

\* The proposer's removal ends its pending change.
NeverProposerRemoved ==
    ~\E i, j \in Ids :
        /\ ch[i].kind = "propose" /\ j > i /\ ch[j].kind = "remove"
        /\ ch[j].arg = ch[i].sg /\ St(j - 1).rp.prop = i

\* Ruling 76: P holds two previous keys at once, each with its own count
\* running.
NeverTwoHeld ==
    ~\E d \in Honest :
        Cardinality({q.key : q \in {q \in prevs[d] : ElapsedOf(d, q) < W}}) >= 2

\* A device accepts a version whose signed recovery fields differ from what
\* it recomputes only under the "stated_prev" mutant; with the lying relay
\* such versions are on the chain, so a configuration of the passing rule
\* that never sees one would test nothing.
NeverStatedLieOnChain ==
    ~\E i \in Ids : i > 1 /\ ch[i].st.rprev # Effect(St(i - 1), ch[i].kind, ch[i].sg,
                                                    ch[i].arg, ch[i].nk, i).rprev
=============================================================================
