---------------------------- MODULE MissionCarry ----------------------------
(*
 * The carry of a kept mission across a forced move.
 *
 * Host A holds the mission (claim 1). The person forces it to host B
 * (claim 2), and may force it again, from B to host C (claim 3), before the
 * first move has settled. A forced-away host does not know of the force at
 * once: it may go on acting until it stops (it learns of the force, or its
 * lease ends), then it only reports.
 *
 * What the mission holds, on each host:
 *   a timer, which becomes due once and, fired, plans the outside effect x;
 *   effect rows for x, one key per host that planned it ("xA", "xB", "xC")
 *     and one for a person's retry ("r"), each planned, started, ok, failed,
 *     or unknown;
 *   one open question, which the person answers once (a shared answer row
 *     that applies where the question is open);
 *   whether it committed a step since its last carry (its revision rising).
 * The holder pushes carries (snapshots of all of that) and intents (one per
 * started effect, later given its one result) to the relay. The relay
 * accepts an owned row only from the head's holder; at a stale claim it
 * accepts only result reports and late reports (intents the old holder
 * recorded offline). A force names the newest carry the relay holds.
 *
 * The new holder imports that carry and the intents: an intent with a result
 * gives the result; an intent without one gives `unknown`; a carried planned
 * row with no intent gives `unknown` unless a park recorded after the carry
 * says nothing changed since it. Until the delay has passed it is `delayed`:
 * it applies answers and the person's acts only. A timer that became due, or
 * an answer written, while another holder's lease was running may already
 * have been acted on there: the new holder acts on it only after the person
 * says so (`run_now`). An unknown row is resolved by its intent's result, or
 * by the person (`it_happened`, `it_did_not`, `retry`); while it is unknown,
 * no other effect x starts.
 *
 * Assumptions, ASSUMED, NOT PROVED:
 *   OverlapCovered  A forced-away host stops acting by the end of its lease,
 *                   and the new holder starts unattended work only after
 *                   that end, as the lease model's OneHolder and
 *                   OverlapBound state. (The liar "overlap_beyond_lease"
 *                   drops it.)
 *   RelayRules      The relay follows its rules (the liars "late_carry" and
 *                   "intent_at_stale" drop one each).
 *   ParkHonest      A park says the truth about what changed since the carry.
 *
 * Rules the design leaves open, modelled here as PROPOSED:
 *   P1 An answer to a question carried open is applied on the new holder
 *      only after the person confirms it, if any other holder since the
 *      fenced carry held it while its lease ran (it was written, or that
 *      holder took the mission, before that lease ended), unless a park
 *      recorded after the carry says nothing changed since. The same holds
 *      for a carried mailbox entry, and the timer stands for both: a due
 *      timer's window covers every such holder, not only the last.
 *   P2 The new holder imports the intents of every claim from the fenced
 *      carry's claim to the forced claim, not only the forced claim's: after
 *      a second force, the forced host may have written no carry.
 *   P3 A force's delay covers what is left of every earlier force's delay,
 *      and the window in which a timer or an answer may have been acted on
 *      ends at the latest lease end of every earlier holder.
 *   P4 The holder resolves a carried unknown from the result of its intent,
 *      whatever claim the intent was made under.
 *
 * Limits: one outside effect and one question; a forced-away host does not
 * return; an orderly move is not modelled; crashes are in the step model.
 *
 * `Flaw` selects a configuration:
 *   "none"                 the design with the proposed rules
 *   "timer_no_window"      the new holder fires a carried timer without
 *                          asking, even inside another holder's lease
 *   "planned_stays"        a carried planned row with no intent stays
 *                          planned, with no park
 *   "no_unknown_refusal"   an effect starts while another row for it is
 *                          unknown
 *   "drop_planned"         a carried planned row with no intent is dropped
 *   "forced_claim_intents" the import reads only the forced claim's
 *                          intents (the rule as written)
 *   "late_carry"           the relay accepts a carry from a forced-away host,
 *                          and the import reads the newest carry
 *   "intent_at_stale"      the relay accepts a new intent at a stale claim
 *   "import_older"         the import may read an older carry than the fenced
 *                          one
 *   "answer_not_open"      an answer applies to a question that is not open
 *   "answer_trusted"       the new holder applies an answer without asking,
 *                          even inside another holder's lease
 *   "own_lease_only"       a force's delay and window cover only the last
 *                          holder's lease
 *   "overlap_beyond_lease" a forced-away host acts after its lease end
 *)

EXTENDS Integers, FiniteSets, Sequences

CONSTANTS
    Parts,     \* the parts checked: a subset of {"timer", "answer"}
    MaxForces, \* 1 or 2
    MaxPush,   \* carries pushed in all
    Flaw

Hosts == {"A", "B", "C"}
ClaimOf == [h \in Hosts |-> CASE h = "A" -> 1 [] h = "B" -> 2 [] OTHER -> 3]
Keys == {"xA", "xB", "xC", "r"}
KeyOf == [h \in Hosts |-> "x" \o h]
\* The claim a key was minted under ("r" is a retry on the current holder).
KeyClaim(k, h) == CASE k = "xA" -> 1 [] k = "xB" -> 2 [] k = "xC" -> 3
                       [] OTHER -> ClaimOf[h]
None == "none"
NoFx == [k \in Keys |-> None]

VARIABLES
    head,      \* the holder the relay names
    prev,      \* hosts forced away, in order
    role,      \* "idle", "held", "delayed", "away"
    stopped,   \* a forced-away host has stopped acting
    ended,     \* a forced-away host's lease has ended
    tm,        \* the timer on each host: "none", "waiting", "fired"
    due,       \* the timer is due
    dueRisk,   \* hosts whose lease ran when the timer became due
    fx,        \* effect rows on each host
    lint,      \* intents a host recorded and has not pushed
    rint,      \* intents at the relay: "none", "open", "ok"
    q,         \* the question on each host: "none", "open", "answered", "moved_away"
    ansRow,    \* the person's answer exists
    ansRisk,   \* hosts whose lease ran when the answer was written
    ok2,       \* inputs the person confirmed on each host ("timer", "answer")
    dirty,     \* a host committed a step since its last accepted carry
    carries,   \* carries the relay accepted: [n, tm, fx, q, by]
    pushes,
    fenced,    \* the carry the latest force names
    park,      \* [rec, clean]: A's park, recorded after the newest carry
    perf,      \* ghost: times x was carried out
    allow,     \* ghost: 1 + the person's retries and confirmations
    applied,   \* ghost: times the answer was applied
    aallow,    \* ghost: 1 + the person's confirmations of the answer
    bad

vars == <<head, prev, role, stopped, ended, tm, due, dueRisk, fx, lint, rint, q,
          ansRow, ansRisk, ok2, dirty, carries, pushes, fenced, park, perf, allow,
          applied, aallow, bad>>

NoCarry == [n |-> 0, seq |-> 0, tm |-> "none", fx |-> NoFx, q |-> "none", by |-> "none"]

Init ==
    /\ head = "A" /\ prev = <<>>
    /\ role = [h \in Hosts |-> IF h = "A" THEN "held" ELSE "idle"]
    /\ stopped = [h \in Hosts |-> FALSE]
    /\ ended = [h \in Hosts |-> FALSE]
    /\ tm = [h \in Hosts |-> IF h = "A" THEN "waiting" ELSE "none"]
    /\ due = FALSE /\ dueRisk = {}
    /\ fx = [h \in Hosts |-> NoFx]
    /\ lint = [h \in Hosts |-> {}]
    /\ rint = [k \in Keys |-> None]
    /\ q = [h \in Hosts |-> IF h = "A" /\ "answer" \in Parts THEN "open" ELSE "none"]
    /\ ansRow = FALSE /\ ansRisk = {}
    /\ ok2 = [h \in Hosts |-> {}]
    /\ dirty = [h \in Hosts |-> FALSE]
    /\ carries = {[NoCarry EXCEPT !.n = 1, !.tm = "waiting", !.q = IF "answer" \in Parts THEN "open" ELSE "none",
                          !.by = "A"]}
    /\ pushes = 0
    /\ fenced = NoCarry
    /\ park = [rec |-> FALSE, clean |-> FALSE]
    /\ perf = 0 /\ allow = 1 /\ applied = 0 /\ aallow = 1
    /\ bad = {}

Prev == {prev[i] : i \in DOMAIN prev}
Last == IF prev = <<>> THEN None ELSE prev[Len(prev)]

\* A host acting unattended: it holds, or it is forced away and has not
\* stopped (it does not know yet).
Acting(h) == role[h] = "held" /\ ~stopped[h]
\* A host that may take the person's acts and answers.
Attended(h) == role[h] \in {"held", "delayed"} /\ ~stopped[h]

\* Hosts whose lease may run (holders, and forced-away hosts whose
\* lease has not ended). A clean park after the carry clears A.
Running == {h \in Hosts : (h = head \/ h \in Prev) /\ ~ended[h]}
Cleared == IF park.rec /\ park.clean THEN {"A"} ELSE {}
\* The holders before h, which h knows of from the chain (a forced-away host
\* does not know of the holders after it).
Earlier(h) == CASE h = "A" -> {} [] h = "B" -> {"A"} [] OTHER -> {"A", "B"}
Before(h) == CASE h = "B" -> {"A"} [] h = "C" -> {"B"} [] OTHER -> {}
\* An earlier holder may have acted on an input that came while `risk` ran.
Risky(risk, h) ==
    LET others == (risk \cap Earlier(h)) \ Cleared
        considered == IF Flaw = "own_lease_only" THEN others \cap Before(h) ELSE others
    IN considered # {}

Commit(h) == dirty' = [dirty EXCEPT ![h] = TRUE]

UnknownX(h) == \E k \in Keys : fx[h][k] = "unknown"

-----------------------------------------------------------------------------

Due ==
    /\ "timer" \in Parts /\ ~due
    /\ due' = TRUE /\ dueRisk' = Running
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, fx, lint, rint, q, ansRow,
                   ansRisk, ok2, dirty, carries, pushes, fenced, park, perf, allow, applied,
                   aallow, bad>>

\* The timer fires and plans x. Inside another holder's lease it waits for
\* the person's `run_now` (maybe_ran).
Fire(h) ==
    /\ Acting(h) /\ due /\ tm[h] = "waiting" /\ fx[h][KeyOf[h]] = None
    /\ ~Risky(dueRisk, h) \/ "timer" \in ok2[h] \/ Flaw = "timer_no_window"
    /\ Commit(h)
    /\ tm' = [tm EXCEPT ![h] = "fired"]
    /\ fx' = [fx EXCEPT ![h][KeyOf[h]] = "planned"]
    /\ UNCHANGED <<head, prev, role, stopped, ended, due, dueRisk, lint, rint, q, ansRow,
                   ansRisk, ok2, carries, pushes, fenced, park, perf, allow, applied, aallow,
                   bad>>

\* The person's `run_now` on an input another holder may have acted on.
RunNow(h, what) ==
    /\ h = head /\ role[h] \in {"held", "delayed"} /\ what \notin ok2[h]
    /\ IF what = "timer" THEN tm[h] = "waiting" /\ due /\ Risky(dueRisk, h)
       ELSE ansRow /\ q[h] = "open" /\ Risky(ansRisk, h)
    /\ ok2' = [ok2 EXCEPT ![h] = @ \cup {what}]
    /\ allow' = IF what = "timer" THEN allow + 1 ELSE allow
    /\ aallow' = IF what = "answer" THEN aallow + 1 ELSE aallow
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, fx, lint, rint,
                   q, ansRow, ansRisk, dirty, carries, pushes, fenced, park, perf, applied,
                   bad>>

\* Intent: the row is started and its intent recorded. The person's retry is
\* attended; an effect of the timer is unattended.
Start(h, k) ==
    /\ fx[h][k] = "planned"
    /\ IF k = "r" THEN Attended(h) ELSE Acting(h)
    /\ ~UnknownX(h) \/ Flaw = "no_unknown_refusal"
    /\ fx' = [fx EXCEPT ![h][k] = "started"]
    /\ lint' = [lint EXCEPT ![h] = @ \cup {k}]
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, rint, q, ansRow,
                   ansRisk, ok2, carries, pushes, fenced, park, perf, allow, applied, aallow,
                   bad>>

\* The intent reaches the relay, accepted only from the head's holder.
PushIntent(h, k) ==
    /\ k \in lint[h] /\ ~stopped[h]
    /\ head = h \/ Flaw = "intent_at_stale"
    /\ lint' = [lint EXCEPT ![h] = @ \ {k}]
    /\ rint' = [rint EXCEPT ![k] = IF fx[h][k] = "ok" THEN "ok" ELSE "open"]
    /\ bad' = IF head # h THEN bad \cup {"stale_write"} ELSE bad
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, fx, q, ansRow,
                   ansRisk, ok2, dirty, carries, pushes, fenced, park, perf, allow, applied,
                   aallow>>

\* The executor carries x out; its result is ok.
Perform(h, k) ==
    /\ fx[h][k] = "started" /\ ~stopped[h] /\ role[h] # "idle"
    /\ fx' = [fx EXCEPT ![h][k] = "ok"]
    /\ perf' = perf + 1
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, lint, rint, q,
                   ansRow, ansRisk, ok2, dirty, carries, pushes, fenced, park, allow, applied,
                   aallow, bad>>

\* A result report (the one update of an intent at the relay), or a late
\* report of an intent recorded offline, pushed after the host stopped. Both
\* are accepted at a stale claim; neither starts anything.
Report(h, k) ==
    /\ fx[h][k] = "ok"
    /\ \/ rint[k] = "open" /\ k \notin lint[h]
       \/ k \in lint[h] /\ stopped[h]
    /\ rint' = [rint EXCEPT ![k] = "ok"]
    /\ lint' = [lint EXCEPT ![h] = @ \ {k}]
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, fx, q, ansRow,
                   ansRisk, ok2, dirty, carries, pushes, fenced, park, perf, allow, applied,
                   aallow, bad>>

\* A rule plans x again on effect.unknown. The kernel refuses such a plan,
\* and its start, while the row is unknown (the row is written failed,
\* unknown_pending), so the plan exists only under "no_unknown_refusal".
RulePlan(h) ==
    /\ Flaw = "no_unknown_refusal"
    /\ Acting(h) /\ UnknownX(h) /\ fx[h]["r"] = None
    /\ fx' = [fx EXCEPT ![h]["r"] = "planned"]
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, lint, rint, q, ansRow,
                   ansRisk, ok2, carries, pushes, fenced, park, perf, allow, applied, aallow,
                   bad>>

\* The holder resolves an unknown from its intent's result (rule P4).
Resolve(h, k) ==
    /\ h = head /\ role[h] # "idle" /\ fx[h][k] = "unknown" /\ rint[k] = "ok"
    /\ fx' = [fx EXCEPT ![h][k] = "ok"]
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, lint, rint, q, ansRow,
                   ansRisk, ok2, carries, pushes, fenced, park, perf, allow, applied, aallow,
                   bad>>

\* The person answers an uncertain outcome. `retry` records it did not
\* happen and plans the same effect under a new key.
PersonResolve(h, k, c) ==
    /\ h = head /\ role[h] \in {"held", "delayed"} /\ fx[h][k] = "unknown"
    /\ c = "retry" => fx[h]["r"] = None
    /\ fx' = [fx EXCEPT ![h][k] = IF c = "happened" THEN "ok" ELSE "failed",
                        ![h]["r"] = IF c = "retry" THEN "planned" ELSE @]
    /\ allow' = IF c = "retry" THEN allow + 1 ELSE allow
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, lint, rint, q, ansRow,
                   ansRisk, ok2, carries, pushes, fenced, park, perf, applied, aallow, bad>>

\* The holder pushes a carry; the relay accepts it only from the head's
\* holder. A newer carry makes an earlier park stale.
PushCarry(h) ==
    /\ pushes < MaxPush /\ ~stopped[h] /\ role[h] \in {"held", "delayed"}
    /\ head = h \/ Flaw = "late_carry"
    /\ carries' = carries \cup {[n |-> ClaimOf[h], seq |-> pushes + 1, tm |-> tm[h], fx |-> fx[h],
                                 q |-> q[h], by |-> h]}
    /\ pushes' = pushes + 1
    /\ dirty' = [dirty EXCEPT ![h] = FALSE]
    /\ park' = [park EXCEPT !.rec = FALSE]
    /\ bad' = IF head # h THEN bad \cup {"stale_write"} ELSE bad
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, fx, lint, rint, q,
                   ansRow, ansRisk, ok2, fenced, perf, allow, applied, aallow>>

\* A parks: on the will-sleep notice it stops acting, and the park records
\* whether anything changed since its newest carry.
Park ==
    /\ head = "A" /\ Acting("A")
    /\ park' = [rec |-> TRUE, clean |-> ~dirty["A"] /\ lint["A"] = {}]
    /\ stopped' = [stopped EXCEPT !["A"] = TRUE]
    /\ UNCHANGED <<head, prev, role, ended, tm, due, dueRisk, fx, lint, rint, q, ansRow,
                   ansRisk, ok2, dirty, carries, pushes, fenced, perf, allow, applied, aallow,
                   bad>>

Newest == CHOOSE c \in carries : \A d \in carries : d.seq <= c.seq

\* The person forces the mission from the head's holder to the next host.
Force(to) ==
    /\ \/ head = "A" /\ to = "B"
       \/ head = "B" /\ to = "C" /\ role["B"] # "idle" /\ MaxForces = 2
    /\ prev' = prev \o <<head>>
    /\ head' = to
    /\ fenced' = Newest
    /\ UNCHANGED <<role, stopped, ended, tm, due, dueRisk, fx, lint, rint, q, ansRow,
                   ansRisk, ok2, dirty, carries, pushes, park, perf, allow, applied, aallow,
                   bad>>

\* Import one row: the carried state, the relay's intent, and the park.
ImportKey(c, k, h) ==
    LET cs == c.fx[k]
        it == rint[k]
        readable == \/ Flaw # "forced_claim_intents"
                    \/ KeyClaim(k, h) = ClaimOf[Last]
        seen == IF readable THEN it ELSE None
        \* The park speaks for the parked host's own tenure only.
        clean == park.rec /\ park.clean /\ Last = "A"
    IN CASE seen = "ok" -> "ok"
         [] seen = "open" -> "unknown"
         [] cs = "planned" -> IF clean \/ Flaw = "planned_stays" THEN "planned"
                              ELSE IF Flaw = "drop_planned" THEN None ELSE "unknown"
         [] cs = "started" -> "unknown"
         [] OTHER -> cs

Import(h) ==
    /\ head = h /\ role[h] = "idle"
    /\ \E c \in carries :
         /\ \/ c = fenced
            \/ Flaw = "late_carry" /\ c = Newest
            \/ Flaw = "import_older" /\ c.seq < fenced.seq
         /\ LET nf == [k \in Keys |-> ImportKey(c, k, h)]
            IN /\ fx' = [fx EXCEPT ![h] = nf]
               \* A row the old holders started, or recorded at the relay,
               \* that the import drops is lost silently.
               /\ bad' = bad \cup (IF \E k \in Keys :
                                         /\ nf[k] = None
                                         /\ c.fx[k] # None \/ rint[k] # None
                                     THEN {"lost"} ELSE {})
                             \cup (IF c # fenced THEN {"unfenced"} ELSE {})
         /\ tm' = [tm EXCEPT ![h] = c.tm]
         /\ q' = [q EXCEPT ![h] = c.q]
    /\ role' = [role EXCEPT ![h] = "delayed"]
    \* The new holder may act on a due timer or a written answer too: it
    \* joins the hosts that may have acted on them.
    /\ dueRisk' = IF due THEN dueRisk \cup {h} ELSE dueRisk
    /\ ansRisk' = IF ansRow THEN ansRisk \cup {h} ELSE ansRisk
    /\ UNCHANGED <<head, prev, stopped, ended, due, lint, rint, ansRow, ok2,
                   dirty, carries, pushes, fenced, park, perf, allow, applied, aallow>>

\* The delay has passed: every earlier holder's lease has ended (rule P3).
Resume(h) ==
    /\ head = h /\ role[h] = "delayed"
    /\ IF Flaw = "own_lease_only" THEN ended[Last] ELSE \A p \in Prev : ended[p]
    /\ role' = [role EXCEPT ![h] = "held"]
    /\ UNCHANGED <<head, prev, stopped, ended, tm, due, dueRisk, fx, lint, rint, q,
                   ansRow, ansRisk, ok2, dirty, carries, pushes, fenced, park, perf, allow,
                   applied, aallow, bad>>

\* A forced-away host stops acting: it learned of the force (its carried
\* question becomes moved_away) or its lease ran out.
Stop(h) ==
    /\ h \in Prev /\ ~stopped[h]
    /\ stopped' = [stopped EXCEPT ![h] = TRUE]
    /\ role' = [role EXCEPT ![h] = "away"]
    /\ q' = [q EXCEPT ![h] = IF @ = "open" THEN "moved_away" ELSE @]
    /\ UNCHANGED <<head, prev, ended, tm, due, dueRisk, fx, lint, rint, ansRow, ansRisk,
                   ok2, dirty, carries, pushes, fenced, park, perf, allow, applied, aallow,
                   bad>>

\* A forced-away host's lease ends; by OverlapCovered it has stopped.
LeaseEnd(h) ==
    /\ h \in Prev /\ ~ended[h]
    /\ stopped[h] \/ Flaw = "overlap_beyond_lease"
    /\ ended' = [ended EXCEPT ![h] = TRUE]
    /\ UNCHANGED <<head, prev, role, stopped, tm, due, dueRisk, fx, lint, rint, q,
                   ansRow, ansRisk, ok2, dirty, carries, pushes, fenced, park, perf, allow,
                   applied, aallow, bad>>

\* The person answers the question (a shared row every host receives).
Answer ==
    /\ "answer" \in Parts /\ ~ansRow
    /\ ansRow' = TRUE /\ ansRisk' = Running
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, fx, lint, rint, q,
                   ok2, dirty, carries, pushes, fenced, park, perf, allow, applied, aallow,
                   bad>>

\* The answer applies on a host where the question is open; attended, so a
\* delayed holder applies it too (and a forced-away host until it stops).
Apply(h) ==
    /\ ansRow /\ Attended(h)
    /\ q[h] = "open" \/ (Flaw = "answer_not_open" /\ q[h] = "moved_away")
    \* Every host checks as if it holds: a forced-away host does not know yet.
    /\ ~Risky(ansRisk, h) \/ "answer" \in ok2[h] \/ Flaw = "answer_trusted"
    /\ q' = [q EXCEPT ![h] = "answered"]
    /\ applied' = applied + 1
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, fx, lint, rint, ansRow,
                   ansRisk, ok2, carries, pushes, fenced, park, perf, allow, aallow, bad>>

\* Under "answer_not_open" only: a host that learned of the force applies the
\* answer to its moved-away question (an attended act, so not blocked).
ApplyAway(h) ==
    /\ Flaw = "answer_not_open" /\ ansRow /\ role[h] = "away" /\ q[h] = "moved_away"
    /\ q' = [q EXCEPT ![h] = "answered"]
    /\ applied' = applied + 1
    /\ UNCHANGED <<head, prev, role, stopped, ended, tm, due, dueRisk, fx, lint, rint,
                   ansRow, ansRisk, ok2, dirty, carries, pushes, fenced, park, perf, allow,
                   aallow, bad>>

Next ==
    \/ Due \/ Park \/ Answer
    \/ \E h \in Hosts :
         \/ Fire(h) \/ PushCarry(h) \/ Import(h) \/ Resume(h) \/ Stop(h) \/ LeaseEnd(h)
         \/ Apply(h) \/ ApplyAway(h) \/ Force(h) \/ RulePlan(h)
         \/ \E w \in {"timer", "answer"} : RunNow(h, w)
         \/ \E k \in Keys :
              \/ Start(h, k) \/ PushIntent(h, k) \/ Perform(h, k) \/ Report(h, k)
              \/ Resolve(h, k)
              \/ \E c \in {"happened", "did_not", "retry"} : PersonResolve(h, k, c)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Properties

TypeOK ==
    /\ head \in Hosts
    /\ pushes \in 0..MaxPush

\* (1) x is carried out no more often than once plus the person's explicit
\* retries and run_now confirmations.
NoDoubleEffect ==
    perf <= allow

\* (2) No effect is lost silently: an import never drops a row an old holder
\* planned, started, or recorded at the relay.
NothingLostSilently ==
    "lost" \notin bad

\* (3) The relay accepts nothing a forced-away host writes after the force,
\* except result and late reports.
NoStaleWrite ==
    "stale_write" \notin bad

\* (4) The answer applies at most once plus the person's confirmations, and
\* only to an open question.
AnswerOnce ==
    applied <= aallow

\* (5) The new holder imports exactly the carry the force names: no row
\* newer than it, and none older.
ImportAsFenced ==
    "unfenced" \notin bad

\* Witnesses: each must be violated, showing the run it names is reachable.
\* A second force, and x carried out by the last holder.
WitnessSecondForce ==
    ~(head = "C" /\ role["C"] = "held" /\ fx["C"]["xC"] = "ok")
\* A carried unknown resolved by the old holder's late report.
WitnessResolvedLate ==
    ~(head = "B" /\ fx["B"]["xA"] = "ok" /\ rint["xA"] = "ok" /\ "xA" \notin lint["A"]
      /\ stopped["A"] /\ fx["A"]["xA"] = "ok")
\* x carried out twice, the second time on the person's run_now.
WitnessRunNow ==
    ~(head = "B" /\ "timer" \in ok2["B"] /\ perf = 2)
\* A carried planned row imported unknown.
WitnessImportedUnknown ==
    ~(head = "B" /\ fx["B"]["xA"] = "unknown")
\* The answer applied on the old holder before it learned of the force, and
\* the question moved away there.
WitnessAnswerMoved ==
    ~(head # "A" /\ q["A"] = "answered" /\ applied = 1 /\ role["A"] = "away")
\* A forced-away host carried x out with its intent refused at the stale
\* claim, kept to send as a late report.
WitnessStaleRefused ==
    ~(head = "B" /\ stopped["A"] /\ "xA" \in lint["A"] /\ fx["A"]["xA"] = "ok"
      /\ rint["xA"] = None)
\* The import read a carry the old holder pushed, with its planned row.
WitnessImportFenced ==
    ~(head = "B" /\ role["B"] # "idle" /\ fenced.seq >= 1 /\ fenced.fx["xA"] # None)
\* The answer applied on the new holder after the person confirmed it.
WitnessAnswerConfirmed ==
    ~(head # "A" /\ "answer" \in ok2[head] /\ q[head] = "answered")
=============================================================================
