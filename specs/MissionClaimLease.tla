---------------------------- MODULE MissionClaimLease ----------------------------
(*
 * One running host for a kept mission: the lease, parking, and the lock-delay
 * of a forced move.
 *
 * Host A holds the mission's claim; the person may force it to host B once.
 * Time is integer ticks of real time. A has two clocks: a continuous clock
 * that counts sleep and a calendar clock; each reads real time minus a lag.
 * The relay reads real time, or real time + Eps on its other server. A sends
 * confirmation requests, each with both clocks' readings at the send, the lease length it asks for, and its park epoch. The
 * relay answers in any order; before answering it records the lease end
 * bound, the largest of (its reading + lease + Drift) over every answer, and
 * the newest epoch it confirmed. An answer that names A and was sent with A's
 * current park epoch makes A's claim `held` with a lease that runs until the
 * send readings + the lease: the lease holds only while BOTH clocks show less
 * than the lease since the send, and their two elapsed times agree within a
 * small tolerance, Drift here (a disagreement voids it). Other suspicions
 * (a late tick, a wake notice, a network change) void the lease the same
 * way; they are not modelled. In the configurations where the calendar clock
 * is corrected after a resume, it jumps forward to real time once, at any
 * tick, never back past the send, and A does not act until it has.
 *
 * A commits an unattended step only if, at the commit, its claim is held and
 * its lease is valid. An outside effect reaches outside within Delta of a
 * lease check (A5), so A may act while its lease was valid at some tick in
 * the last Delta. On the will-sleep notice A, in one transaction, raises its
 * park epoch and voids its claim (`unconfirmed`); then it sends a park
 * message, which the relay records if its epoch is newer than the newest it
 * confirmed.
 *
 * A force names B. The relay stamps a delay: 0 if A is parked, else
 * max(0, lease end bound + Delta + Eps - its reading). From the force on, the
 * relay's answers name B. B receives the acknowledgement and waits the delay
 * + Drift on its own clock, which may run fast by up to Drift, before it acts.
 *
 * Assumptions, stated and not proved:
 *   A1  The relay follows its rules: it appends at the head after its checks,
 *       answers heads truthfully, refuses rows at a stale claim, and writes
 *       the lease end bound, the park mark, and the delay stamp durably before
 *       answering. (The liar "withhold" drops it.)
 *   A2a The relay's servers agree within Eps and run within the rate bound.
 *       (Modelled: each relay reading is real time or real time + Eps.)
 *   A2b ASSUMED, NOT PROVED, on every host: no clock stops without a notice;
 *       the continuous clock never runs backwards, counts sleep, and runs
 *       within the rate bound. (Modelled: A's continuous clock may lose up to
 *       Drift ticks and B's may gain up to Drift. The configurations
 *       "clock_stops" and "clock_stops_capped" drop it and must fail: no lease
 *       closes a stop of every clock without a notice. Residual overlap when
 *       it fails: the lease left after the resume, at most Delta on a host
 *       that is not suspend-safe.)
 *   A3  A reboot voids every lease. (A reboot is modelled as a sleep.)
 *   A4  A restored or copied store is caught before any claim route serves it.
 *       (Not modelled here.)
 *   A5  Every act a lease check permits reaches the outside within Delta of
 *       the check. (Modelled.)
 *   A6  Whoever signs with the app keys is the person. (MissionClaimChain
 *       checks that only the person's signature forces.)
 *   A7  The person did not choose "start now". (The constant StartNow; with
 *       it, OneHolder is not claimed.)
 *
 * `Flaw` selects a liar configuration:
 *   "none"               the design as modelled
 *   "no_lock_delay"      the relay stamps no delay
 *   "check_at_compute"   a step checks the lease when it is computed, not at
 *                        its commit
 *   "park_before_void"   the park message is sent before the claim is voided
 *   "keep_last"          the relay keeps the last answer's lease end, not the
 *                        largest
 *   "accept_old"         an answer to a request sent before the last void
 *                        restores `held`
 *   "withhold"           the relay withholds the force from A and keeps
 *                        confirming it (A1 dropped)
 *   "clock_stops"        both of A's clocks stop while it is suspended with no
 *                        will-sleep notice and stay wrong (A2b dropped; fails)
 *   "clock_stops_capped" as "clock_stops", with A's lease capped at Delta, as
 *                        for a host that is not suspend-safe (A2b dropped;
 *                        fails, documenting the assumption)
 *   "two_clock_corrected" as "clock_stops_capped", but the calendar clock is
 *                        corrected after the resume, before A's next act; the
 *                        two-clock lease predicate then voids the lease (passes)
 *   "one_clock_corrected" as "two_clock_corrected", with a lease predicate
 *                        that reads only the continuous clock (fails)
 *)

EXTENDS Integers

CONSTANTS
    Horizon,   \* Last tick of real time
    WLong,     \* The lease A normally asks for
    WShort,    \* A shorter lease A may ask for instead
    Delta,     \* The act bound
    Drift,     \* The rate bound over the horizon, in ticks
    Eps,       \* The relay's servers' disagreement
    MaxReqs,   \* Confirmation requests A sends
    MaxSleeps, \* Sleeps of A
    StartNow,  \* The person's "start now" on the force
    Flaw

None == -1
\* Both of A's clocks stop while it is suspended with no notice.
ClockStops == Flaw \in {"clock_stops", "clock_stops_capped", "two_clock_corrected",
                         "one_clock_corrected"}
\* The calendar clock is corrected after a resume, before A's next act.
Corrected == Flaw \in {"two_clock_corrected", "one_clock_corrected"}
\* The lease predicate reads only the continuous clock.
OneClock == Flaw = "one_clock_corrected"
Ws == IF Flaw \in {"clock_stops_capped", "two_clock_corrected", "one_clock_corrected"}
      THEN {Delta} ELSE {WLong, WShort}
Tol == Drift

VARIABLES
    t,           \* real time
    lag,         \* A's clocks: [c, k] real time minus the continuous (c) and the
                 \* calendar (k) clock, and whether A was suspended (s)
    awake,       \* A is awake
    stateA,      \* "held", "unconfirmed", "lost"
    lease,       \* A's lease: [sc, sk, w], both clocks' readings at the send of the
                 \* confirming request, and its length
    validAt,     \* the last real time A's lease was valid, or None
    epoch,       \* A's park epoch
    voidPending, \* liar park_before_void: parked at the relay, not yet voided
    reqs,        \* requests in flight: [sendC, w, ep]
    answers,     \* answers in flight: [sendC, w, ep, head]
    sent,
    leaseEnd,    \* the relay's lease end bound, on its clock
    grantMax,    \* ghost: the largest lease end any answer granted
    confEpoch,   \* the newest epoch the relay confirmed
    parked,      \* the relay's park mark
    head,        \* "A" or "B"
    delay,       \* the stamped delay, or None before a force
    bReady,      \* real time from which B acts, or None
    prep,        \* liar check_at_compute: "none", "ok", "no"
    aNow,        \* A acted in this tick (one act per tick, to bound the search)
    bOn,         \* B has acted
    bad

vars == <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, reqs, answers,
          sent, leaseEnd, grantMax, confEpoch, parked, head, delay, bReady, prep, aNow,
          bOn, bad>>

Init ==
    /\ t = 0 /\ lag = [c |-> 0, k |-> 0, s |-> FALSE] /\ awake = TRUE
    /\ stateA = "unconfirmed" /\ lease = [sc |-> 0, sk |-> 0, w |-> 0] /\ validAt = None /\ epoch = 0
    /\ voidPending = FALSE
    /\ reqs = {} /\ answers = {} /\ sent = 0
    /\ leaseEnd = None /\ grantMax = None /\ confEpoch = 0 /\ parked = FALSE
    /\ head = "A" /\ delay = None /\ bReady = None
    /\ prep = "none" /\ aNow = FALSE /\ bOn = FALSE
    /\ bad = {}

Max(a, b) == IF a > b THEN a ELSE b
ClockA == t - lag.c
CalA == t - lag.k
Abs(x) == IF x < 0 THEN -x ELSE x
\* Both clocks show less than the lease since the send, and their elapsed
\* times agree within Tol; the one-clock liar reads only the continuous clock.
ValidAt(l, cc, ck) ==
    /\ cc < l.sc + l.w
    /\ OneClock \/ (ck < l.sk + l.w /\ Abs((cc - l.sc) - (ck - l.sk)) <= Tol)
\* A does not act after a resume until its calendar clock is corrected.
CalOK == ~(Corrected /\ lag.k > 0)
LeaseValid == stateA = "held" /\ ValidAt(lease, ClockA, CalA) /\ CalOK
TwoIfA == IF ~StartNow /\ bOn THEN {"two"} ELSE {}

\* Real time passes. A's clock may lose a tick within the rate bound; under
\* the clock-stop liars it stops while A is suspended.
Tick ==
    /\ t < Horizon
    /\ t' = t + 1
    /\ \E slow \in {0, 1} :
        lag' = IF ClockStops /\ ~awake THEN [lag EXCEPT !.c = @ + 1, !.k = @ + 1]
               ELSE IF slow = 1 /\ lag.c < Drift THEN [lag EXCEPT !.c = @ + 1] ELSE lag
    /\ aNow' = FALSE
    \* A checks only while it runs.
    /\ validAt' = IF awake /\ stateA = "held" /\ ValidAt(lease, t + 1 - lag'.c, t + 1 - lag'.k)
                     /\ ~(Corrected /\ lag'.k > 0)
                  THEN t + 1 ELSE validAt
    /\ UNCHANGED <<awake, stateA, lease, epoch, voidPending, reqs, answers, sent,
                   leaseEnd, grantMax, confEpoch, parked, head, delay, bReady, prep, bOn, bad>>

Send(w) ==
    /\ awake /\ sent < MaxReqs /\ stateA # "lost"
    /\ reqs' = reqs \cup {[sendC |-> ClockA, sendK |-> CalA, w |-> w, ep |-> epoch]}
    /\ sent' = sent + 1
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, answers,
                   leaseEnd, grantMax, confEpoch, parked, head, delay, bReady, prep, aNow,
                   bOn, bad>>

\* The relay answers a request on one of its servers, or the request is lost.
RelayAnswer(r, off) ==
    /\ r \in reqs
    /\ reqs' = reqs \ {r}
    /\ LET now == t + off
           names == IF Flaw = "withhold" THEN "A" ELSE head
           e == now + r.w + Drift
       IN /\ answers' = answers \cup {[sendC |-> r.sendC, sendK |-> r.sendK, w |-> r.w,
                                       ep |-> r.ep, head |-> names]}
          /\ leaseEnd' = IF names # "A" THEN leaseEnd
                         ELSE IF Flaw = "keep_last" THEN e ELSE Max(leaseEnd, e)
          /\ grantMax' = IF names = "A" THEN Max(grantMax, e) ELSE grantMax
          /\ confEpoch' = IF names = "A" THEN Max(confEpoch, r.ep) ELSE confEpoch
          /\ parked' = IF names = "A" /\ r.ep > confEpoch THEN FALSE ELSE parked
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, sent,
                   head, delay, bReady, prep, aNow, bOn, bad>>

Drop(r) ==
    /\ r \in reqs
    /\ reqs' = reqs \ {r}
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, answers,
                   sent, leaseEnd, grantMax, confEpoch, parked, head, delay, bReady, prep,
                   aNow, bOn, bad>>

\* A receives an answer. Only an answer to a request sent with its current
\* park epoch restores `held`; an answer naming B makes the claim lost.
Receive(a) ==
    /\ a \in answers /\ awake
    /\ answers' = answers \ {a}
    /\ IF a.head # "A"
       THEN /\ stateA' = "lost" /\ UNCHANGED <<lease, validAt, bad>>
       ELSE IF stateA # "lost" /\ (a.ep = epoch \/ Flaw = "accept_old")
       THEN /\ stateA' = "held"
            /\ LET nl == IF a.sendC + a.w >= lease.sc + lease.w
                         THEN [sc |-> a.sendC, sk |-> a.sendK, w |-> a.w] ELSE lease
               IN /\ lease' = nl
                  /\ validAt' = IF ValidAt(nl, ClockA, CalA) /\ CalOK THEN t ELSE validAt
            /\ bad' = IF a.ep # epoch THEN bad \cup {"old_confirm"} ELSE bad
       ELSE UNCHANGED <<stateA, lease, validAt, bad>>
    /\ UNCHANGED <<t, lag, awake, epoch, voidPending, reqs, sent, leaseEnd, grantMax,
                   confEpoch, parked, head, delay, bReady, prep, aNow, bOn>>

\* The will-sleep notice: void, then park (the relay may not hear the park).
\* Under "park_before_void" the park is sent first and A voids later.
Sleep(heard) ==
    /\ awake /\ ~voidPending /\ epoch < MaxSleeps
    /\ epoch' = epoch + 1
    /\ IF Flaw = "park_before_void"
       THEN /\ voidPending' = TRUE /\ UNCHANGED <<awake, stateA, validAt>>
       ELSE /\ awake' = FALSE
            /\ stateA' = IF stateA = "lost" THEN "lost" ELSE "unconfirmed"
            /\ validAt' = None
            /\ UNCHANGED voidPending
    /\ parked' = IF heard /\ epoch + 1 > confEpoch THEN TRUE ELSE parked
    /\ prep' = "none"
    /\ UNCHANGED <<t, lag, lease, reqs, answers, sent, leaseEnd, grantMax, confEpoch,
                   head, delay, bReady, aNow, bOn, bad>>

LateVoid ==
    /\ voidPending
    /\ voidPending' = FALSE /\ awake' = FALSE
    /\ stateA' = IF stateA = "lost" THEN "lost" ELSE "unconfirmed"
    /\ validAt' = None /\ prep' = "none"
    /\ UNCHANGED <<t, lag, lease, epoch, reqs, answers, sent, leaseEnd, grantMax,
                   confEpoch, parked, head, delay, bReady, aNow, bOn, bad>>

\* A suspend with no will-sleep notice (clock-stop liars only): nothing voids.
Suspend ==
    /\ ClockStops /\ awake /\ ~lag.s
    /\ awake' = FALSE
    /\ lag' = [lag EXCEPT !.s = TRUE]
    /\ UNCHANGED <<t, stateA, lease, validAt, epoch, voidPending, reqs, answers,
                   sent, leaseEnd, grantMax, confEpoch, parked, head, delay, bReady, prep,
                   aNow, bOn, bad>>

Wake ==
    /\ ~awake /\ ~voidPending
    /\ awake' = TRUE
    /\ validAt' = IF LeaseValid THEN t ELSE validAt
    /\ UNCHANGED <<t, lag, stateA, lease, epoch, voidPending, reqs, answers,
                   sent, leaseEnd, grantMax, confEpoch, parked, head, delay, bReady, prep,
                   aNow, bOn, bad>>

\* Liar only: a step computed with the lease checked then.
Prepare ==
    /\ Flaw = "check_at_compute" /\ awake /\ prep = "none"
    /\ prep' = IF LeaseValid THEN "ok" ELSE "no"
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, reqs,
                   answers, sent, leaseEnd, grantMax, confEpoch, parked, head, delay,
                   bReady, aNow, bOn, bad>>

\* A commits an unattended step; the lease predicate is inside the commit.
Commit ==
    /\ awake /\ ~aNow
    /\ IF Flaw = "check_at_compute" THEN prep = "ok" ELSE LeaseValid
    /\ prep' = "none" /\ aNow' = TRUE
    /\ bad' = bad \cup TwoIfA \cup (IF LeaseValid THEN {} ELSE {"stale_step"})
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, reqs,
                   answers, sent, leaseEnd, grantMax, confEpoch, parked, head, delay,
                   bReady, bOn>>

\* An outside effect lands within Delta of a check that found the lease valid.
Land ==
    /\ ~aNow /\ validAt # None /\ t <= validAt + Delta
    /\ aNow' = TRUE
    /\ bad' = bad \cup TwoIfA
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, reqs,
                   answers, sent, leaseEnd, grantMax, confEpoch, parked, head, delay,
                   bReady, prep, bOn>>

\* The person forces the claim to B, and the relay stamps the delay.
Force(off) ==
    /\ delay = None
    /\ LET now == t + off
           d == IF StartNow \/ parked \/ Flaw = "no_lock_delay" \/ leaseEnd = None THEN 0
                ELSE Max(0, leaseEnd + Delta + Eps - now)
       IN /\ delay' = d
          /\ bad' = IF ~StartNow /\ ~parked /\ grantMax # None /\ now + d < grantMax + Delta
                    THEN bad \cup {"short_delay"} ELSE bad
    /\ head' = "B"
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, reqs,
                   answers, sent, leaseEnd, grantMax, confEpoch, parked, bReady, prep,
                   aNow, bOn>>

\* B receives the acknowledgement; its clock may run fast by up to Drift.
AckB(fast) ==
    /\ delay # None /\ bReady = None
    /\ bReady' = t + delay + Drift - fast
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, reqs,
                   answers, sent, leaseEnd, grantMax, confEpoch, parked, head, delay, prep,
                   aNow, bOn, bad>>

ActB ==
    /\ bReady # None /\ t >= bReady /\ ~bOn
    /\ bOn' = TRUE
    /\ UNCHANGED <<t, lag, awake, stateA, lease, validAt, epoch, voidPending, reqs,
                   answers, sent, leaseEnd, grantMax, confEpoch, parked, head, delay,
                   bReady, prep, aNow, bad>>

\* After a resume, the calendar clock is corrected (once): it jumps forward
\* to real time, never back past the send.
CalendarFix ==
    /\ Corrected /\ awake /\ lag.k > 0
    /\ lag' = [lag EXCEPT !.k = 0]
    /\ UNCHANGED <<t, awake, stateA, lease, validAt, epoch, voidPending, reqs, answers,
                   sent, leaseEnd, grantMax, confEpoch, parked, head, delay, bReady, prep,
                   aNow, bOn, bad>>

Next ==
    \/ Tick
    \/ \E w \in Ws : Send(w)
    \/ \E r \in reqs : Drop(r) \/ \E off \in {0, Eps} : RelayAnswer(r, off)
    \/ \E a \in answers : Receive(a)
    \/ \E h \in BOOLEAN : Sleep(h)
    \/ LateVoid \/ Suspend \/ Wake \/ CalendarFix
    \/ Prepare \/ Commit \/ Land
    \/ \E off \in {0, Eps} : Force(off)
    \/ \E f \in 0..Drift : AckB(f)
    \/ ActB

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ t \in 0..Horizon
    /\ stateA \in {"held", "unconfirmed", "lost"}

\* A acts unattended only before B's first act: actions in one tick are
\* ordered, so an act of A after B started, in any tick, is an overlap
\* (unless the person chose "start now").
OneHolder ==
    "two" \notin bad

\* A force's delay covers every lease the relay granted, plus Delta.
DelayCoversEveryLease ==
    "short_delay" \notin bad

\* No answer to a request sent before the latest void restores `held`.
ConfirmAfterVoid ==
    "old_confirm" \notin bad

\* No unattended step commits on a host whose lease is not valid at the commit.
NoStaleStep ==
    "stale_step" \notin bad
=============================================================================
