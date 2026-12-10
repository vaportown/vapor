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
 *   effect rows for x, one key per claim that planned it ("xA", "xB", "xC")
 *     and one for a person's retry on the current holder ("r"), each
 *     planned, started, ok, failed, or unknown;
 *   one open question, which the person answers once; the relay serves the
 *     answer to a host, and the step on it either starts an outside effect
 *     or reaches a child (outward), or does neither;
 *   whether it committed a step since its last carry (its revision rising).
 * The holder pushes carries (snapshots of all of that) and intents (one per
 * started effect, later given its one result) to the relay. The relay
 * accepts an owned row only from the head's holder; at a stale claim it
 * accepts only result reports and late reports (intents the old holder
 * recorded offline). A force names the newest carry the relay holds. A host
 * may park: it stops acting, and the park records whether anything changed
 * since its newest carry.
 *
 * The rules for the forced carry, as the model has them:
 *   R1 Import. The new holder imports the carry the force names and the
 *      intents of every claim from that carry's claim to the forced claim:
 *      an intent with a result gives the result; an intent without one
 *      gives `unknown`; a carried planned row with no intent gives `unknown`
 *      unless a clean park by the forced host, recorded after the carry,
 *      says nothing changed since. A planned row kept that way is re-keyed
 *      to the new holder's claim, so no effect starts under a stale claim.
 *   R2 Delay. The new holder is `delayed` (it takes answers and the
 *      person's acts only) until every earlier holder's lease has ended. A
 *      park ends the parked holder's own lease term only.
 *   R3 Timer window. A timer that became due while another holder's lease
 *      ran, up to the latest lease end of every holder since the fenced
 *      carry, may have fired there: the new holder fires it only after the
 *      person says so (`run_now`). A clean park clears the parked holder.
 *   R4 Answer. A carried open answer is put to the person only when the
 *      relay served it to an earlier holder during that holder's lease, with
 *      no clean park by that holder after it, and the step on it is
 *      outward. Otherwise it is applied without asking: the old holder's
 *      local state is thrown away, so a second application changes nothing
 *      outside. A force from a host that never pulled the answer asks
 *      nothing. For that, the relay serves no new entry to a forced-away
 *      host: its pull after the force gets the force notice only.
 *   R5 Unknown. An unknown row is resolved by its intent's result, under
 *      any claim, or by the person (`it_happened`, `it_did_not`, `retry`);
 *      while it is unknown, no other effect x starts.
 *
 * Assumptions, ASSUMED, NOT PROVED:
 *   OneHolder       A forced-away host stops acting by the end of its lease,
 *                   and the new holder starts unattended work only after
 *                   that end. This is the lease model's OneHolder, which
 *                   needs clocks that do not stop unannounced. It is not the
 *                   lease model's OverlapBound: with a clock that froze and
 *                   was not corrected at resume, the old host may act for up
 *                   to its remaining lease plus the clock bound after the
 *                   new holder starts, so a double run within that overlap
 *                   remains possible, and the force screen says so. The liar
 *                   "overlap_beyond_lease" drops this assumption and fails
 *                   NoDoubleEffect. For two forces it also assumes that the
 *                   second force's stamp covers the first holder's lease;
 *                   the lease model checks one force, and no model checks
 *                   that stamp over time.
 *   RelayRules      The relay follows its rules (the liars "late_carry" and
 *                   "intent_at_stale" drop one each).
 *   ParkHonest      A park says the truth about what changed since the carry.
 *
 * Result not lost: ResultNotLost checks that a result a host observed stays
 * at the relay or in some host's outbox until the relay holds it. That the
 * holder then resolves its unknown row from it is liveness, shown here only
 * by the witness WitnessResolvedLate.
 *
 * Known surviving mutants, each passing every configuration:
 *   - Rule R5 without "under any claim": resolving is liveness (above).
 *   - The relay accepting the old holder's late carry when its revision is
 *     higher, with the stale-write ghost removed: in this shape the force
 *     has fixed the fence, so that carry is never imported, and only
 *     NoStaleWrite checks the relay rule.
 *   - A newer carry leaving the park record standing: a parked host is
 *     stopped and pushes nothing, and a later holder's carry leaves the
 *     record naming the parked host, which the import's own-tenure check
 *     already limits.
 *   - A forced-away host applying the answer after it stopped: equivalent,
 *     because stopping turns its open question into moved_away.
 *   - The new holder asking about an answer despite a clean park: it only
 *     asks too often, which no safety property forbids; the witness
 *     WitnessCleanPark catches it.
 *
 * The timer and the answer are checked in separate configurations. They
 * share no guard except a clean park, so their state spaces multiply when
 * run together; checking each alone is sound for these properties.
 *
 * Limits: one outside effect and one question; a forced-away host does not
 * return; an orderly move is not modelled; crashes are in the step model. A
 * person at the old host's keyboard may act there after its lease (attended
 * acts are not blocked): that is the person's own double act, and the model
 * blocks it. A displaced holder's late reports applied as one batch, and a
 * child's start in flight, are in MissionLateBatch.tla.
 *
 * `Flaw` selects a configuration:
 *   "none"                    the design
 *   "timer_no_window"         the new holder fires a carried timer without
 *                             asking, even inside another holder's lease
 *   "planned_stays"           a carried planned row with no intent stays
 *                             planned, with no park
 *   "keeps_old_key"           a carried planned row kept by a clean park
 *                             keeps the old holder's key
 *   "no_unknown_refusal"      an effect starts while another row for it is
 *                             unknown
 *   "drop_planned"            a carried planned row with no intent is
 *                             dropped
 *   "forced_claim_intents"    the import reads only the forced claim's
 *                             intents
 *   "late_carry"              the relay accepts a carry from a forced-away
 *                             host, and the import reads the newest carry
 *   "intent_at_stale"         the relay accepts a new intent at a stale
 *                             claim
 *   "import_older"            the import may read an older carry than the
 *                             fenced one
 *   "drop_late_reports"       a forced-away host's late reports are thrown
 *                             away
 *   "answer_not_open"         an answer applies to a question that is not
 *                             open
 *   "answer_trusted"          the new holder never asks about an answer
 *   "served_after_carry_only" the new holder asks only about an answer
 *                             served to an earlier holder after the fenced
 *                             carry, not one served before it and left
 *                             unapplied in the carry
 *   "serve_after_force"       the relay serves the answer to a forced-away
 *                             host
 *   "parked_stamp_all"        a parked holder's stamp replaces every
 *                             earlier holder's lease term, in the delay and
 *                             the timer window
 *   "window_last_only"        the timer window ends at the last holder's
 *                             lease end, not every holder's
 *   "overlap_beyond_lease"    a forced-away host acts after its lease end
 *   "park_speaks_for_all"     a clean park speaks for every holder's tenure,
 *                             not only the parked host's
 *)

EXTENDS Integers, FiniteSets, Sequences

CONSTANTS
    Parts,     \* the parts checked: a subset of {"timer", "answer"}
    MaxForces, \* 1 or 2
    MaxPush,   \* carries pushed in all
    Flaw

Hosts == {"A", "B", "C"}
ClaimOf == [h \in Hosts |-> CASE h = "A" -> 1 [] h = "B" -> 2 [] OTHER -> 3]
XKeys == {"xA", "xB", "xC"}
Keys == XKeys \cup {"r"}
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
    stopped,   \* the host has stopped acting (forced away, or parked)
    ended,     \* a forced-away host's lease has ended
    fseq,      \* the seq of the carry each host imported
    tm,        \* the timer on each host: "none", "waiting", "fired"
    due,       \* the timer is due
    dueRisk,   \* hosts whose lease ran while the timer was due
    fx,        \* effect rows on each host
    lint,      \* intents a host recorded and has not pushed
    rint,      \* intents at the relay: "none", "open", "ok"
    q,         \* the question on each host: "none", "open", "answered", "moved_away"
    ansRow,    \* the person's answer exists
    ansOut,    \* the step on the answer is outward
    served,    \* per host: -1, or the carries pushed when the relay served the answer
    ok2,       \* inputs the person confirmed on each host ("timer", "answer")
    dirty,     \* a host committed a step since its last accepted carry
    carries,   \* carries the relay accepted: [n, seq, tm, fx, q, by]
    pushes,
    fenced,    \* the carry the latest force names
    park,      \* [rec, clean, by]: the newest park, recorded after the newest carry
    perf,      \* ghost: times x was carried out
    allow,     \* ghost: 1 + the person's retries and confirmations
    applied,   \* ghost: times an outward answer was applied
    aallow,    \* ghost: 1 + the person's confirmations of the answer
    obs,       \* ghost: keys whose result a host observed
    bad

vars == <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, lint, rint, q,
          ansRow, ansOut, served, ok2, dirty, carries, pushes, fenced, park, perf,
          allow, applied, aallow, obs, bad>>

NoCarry == [n |-> 0, seq |-> 0, tm |-> "none", fx |-> NoFx, q |-> "none", by |-> "none"]

Init ==
    /\ head = "A" /\ prev = <<>>
    /\ role = [h \in Hosts |-> IF h = "A" THEN "held" ELSE "idle"]
    /\ stopped = [h \in Hosts |-> FALSE]
    /\ ended = [h \in Hosts |-> FALSE]
    /\ fseq = [h \in Hosts |-> 0]
    /\ tm = [h \in Hosts |-> IF h = "A" THEN "waiting" ELSE "none"]
    /\ due = FALSE /\ dueRisk = {}
    /\ fx = [h \in Hosts |-> NoFx]
    /\ lint = [h \in Hosts |-> {}]
    /\ rint = [k \in Keys |-> None]
    /\ q = [h \in Hosts |-> IF h = "A" /\ "answer" \in Parts THEN "open" ELSE "none"]
    /\ ansRow = FALSE /\ ansOut = FALSE
    /\ served = [h \in Hosts |-> -1]
    /\ ok2 = [h \in Hosts |-> {}]
    /\ dirty = [h \in Hosts |-> FALSE]
    /\ carries = {[NoCarry EXCEPT !.n = 1, !.tm = "waiting", !.q = IF "answer" \in Parts THEN "open" ELSE "none",
                          !.by = "A"]}
    /\ pushes = 0
    /\ fenced = NoCarry
    /\ park = [rec |-> FALSE, clean |-> FALSE, by |-> None]
    /\ perf = 0 /\ allow = 1 /\ applied = 0 /\ aallow = 1 /\ obs = {}
    /\ bad = {}

Prev == {prev[i] : i \in DOMAIN prev}
Last == IF prev = <<>> THEN None ELSE prev[Len(prev)]

\* A host acting unattended: it holds, or it is forced away and has not
\* stopped (it does not know yet).
Acting(h) == role[h] = "held" /\ ~stopped[h]
\* A host that may take the person's acts and answers.
Attended(h) == role[h] \in {"held", "delayed"} /\ ~stopped[h]

\* Hosts whose lease may run (holders, and forced-away hosts whose
\* lease has not ended).
Running == {h \in Hosts : (h = head \/ h \in Prev) /\ ~ended[h]}
Parked(h) == park.rec /\ park.by = h
\* A clean park after the newest carry clears the parked host's tenure.
Cleared == IF park.rec /\ park.clean THEN {park.by} ELSE {}
\* The holders before h, which h knows of from the chain (a forced-away host
\* does not know of the holders after it).
Earlier(h) == CASE h = "A" -> {} [] h = "B" -> {"A"} [] OTHER -> {"A", "B"}
Before(h) == CASE h = "B" -> {"A"} [] h = "C" -> {"B"} [] OTHER -> {}

\* Rule R3: an earlier holder may have fired the timer while it was due.
TimerRisky(h) ==
    LET others == (dueRisk \cap Earlier(h)) \ Cleared
        considered ==
            CASE Flaw = "window_last_only" -> others \cap Before(h)
              [] Flaw = "parked_stamp_all" /\ \E b \in Before(h) : Parked(b)
                   -> others \cap Before(h)
              [] OTHER -> others
    IN considered # {}

\* Rule R4: an earlier holder may have taken an outward step on the answer.
AnswerRisky(h) ==
    LET pulled == {p \in Earlier(h) \ Cleared :
                     /\ served[p] # -1
                     /\ Flaw = "served_after_carry_only" => served[p] >= fseq[h]}
    IN ansOut /\ pulled # {}

Commit(h) == dirty' = [dirty EXCEPT ![h] = TRUE]

UnknownX(h) == \E k \in Keys : fx[h][k] = "unknown"

-----------------------------------------------------------------------------

Due ==
    /\ "timer" \in Parts /\ ~due
    /\ due' = TRUE /\ dueRisk' = Running
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, fx, lint, rint, q, ansRow,
                   ansOut, served, ok2, dirty, carries, pushes, fenced, park, perf, allow,
                   applied, aallow, obs, bad>>

\* The timer fires and plans x. Inside another holder's window it waits for
\* the person's `run_now` (maybe_ran).
Fire(h) ==
    /\ Acting(h) /\ due /\ tm[h] = "waiting" /\ fx[h][KeyOf[h]] = None
    /\ ~TimerRisky(h) \/ "timer" \in ok2[h] \/ Flaw = "timer_no_window"
    /\ Commit(h)
    /\ tm' = [tm EXCEPT ![h] = "fired"]
    /\ fx' = [fx EXCEPT ![h][KeyOf[h]] = "planned"]
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, due, dueRisk, lint, rint, q,
                   ansRow, ansOut, served, ok2, carries, pushes, fenced, park, perf, allow,
                   applied, aallow, obs, bad>>

\* The person's `run_now` on an input another holder may have acted on.
RunNow(h, what) ==
    /\ h = head /\ role[h] \in {"held", "delayed"} /\ what \notin ok2[h]
    /\ IF what = "timer" THEN tm[h] = "waiting" /\ due /\ TimerRisky(h)
       ELSE ansRow /\ q[h] = "open" /\ AnswerRisky(h)
    /\ ok2' = [ok2 EXCEPT ![h] = @ \cup {what}]
    /\ allow' = IF what = "timer" THEN allow + 1 ELSE allow
    /\ aallow' = IF what = "answer" THEN aallow + 1 ELSE aallow
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, lint,
                   rint, q, ansRow, ansOut, served, dirty, carries, pushes, fenced, park,
                   perf, applied, obs, bad>>

\* Intent: the row is started and its intent recorded. The person's retry is
\* attended; an effect of the timer is unattended. A start under a key of
\* another claim is a stale effect.
Start(h, k) ==
    /\ fx[h][k] = "planned"
    /\ IF k = "r" THEN Attended(h) ELSE Acting(h)
    /\ ~UnknownX(h) \/ Flaw = "no_unknown_refusal"
    /\ fx' = [fx EXCEPT ![h][k] = "started"]
    /\ lint' = [lint EXCEPT ![h] = @ \cup {k}]
    /\ bad' = IF KeyClaim(k, h) # ClaimOf[h] THEN bad \cup {"stale_effect"} ELSE bad
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, rint, q,
                   ansRow, ansOut, served, ok2, carries, pushes, fenced, park, perf, allow,
                   applied, aallow, obs>>

\* The intent reaches the relay, accepted only from the head's holder.
PushIntent(h, k) ==
    /\ k \in lint[h] /\ ~stopped[h]
    /\ head = h \/ Flaw = "intent_at_stale"
    /\ lint' = [lint EXCEPT ![h] = @ \ {k}]
    /\ rint' = [rint EXCEPT ![k] = IF fx[h][k] = "ok" THEN "ok" ELSE "open"]
    /\ bad' = IF head # h THEN bad \cup {"stale_write"} ELSE bad
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, q,
                   ansRow, ansOut, served, ok2, dirty, carries, pushes, fenced, park, perf,
                   allow, applied, aallow, obs>>

\* The executor carries x out; its result is ok, and the host observed it.
Perform(h, k) ==
    /\ fx[h][k] = "started" /\ ~stopped[h] /\ role[h] # "idle"
    /\ fx' = [fx EXCEPT ![h][k] = "ok"]
    /\ perf' = perf + 1
    /\ obs' = obs \cup {k}
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, lint, rint,
                   q, ansRow, ansOut, served, ok2, dirty, carries, pushes, fenced, park,
                   allow, applied, aallow, bad>>

\* A result report (the one update of an intent at the relay), or a late
\* report of an intent recorded offline, pushed after the host stopped. Both
\* are accepted at a stale claim; neither starts anything.
Report(h, k) ==
    /\ fx[h][k] = "ok"
    /\ \/ rint[k] = "open" /\ k \notin lint[h]
          /\ rint' = [rint EXCEPT ![k] = "ok"]
       \/ k \in lint[h] /\ stopped[h]
          /\ rint' = IF Flaw = "drop_late_reports" THEN rint
                     ELSE [rint EXCEPT ![k] = "ok"]
    /\ lint' = [lint EXCEPT ![h] = @ \ {k}]
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, q,
                   ansRow, ansOut, served, ok2, dirty, carries, pushes, fenced, park, perf,
                   allow, applied, aallow, obs, bad>>

\* A rule plans x again on effect.unknown. The kernel refuses such a plan,
\* and its start, while the row is unknown (the row is written failed,
\* unknown_pending), so the plan exists only under "no_unknown_refusal".
RulePlan(h) ==
    /\ Flaw = "no_unknown_refusal"
    /\ Acting(h) /\ UnknownX(h) /\ fx[h]["r"] = None
    /\ fx' = [fx EXCEPT ![h]["r"] = "planned"]
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, lint, rint,
                   q, ansRow, ansOut, served, ok2, carries, pushes, fenced, park, perf,
                   allow, applied, aallow, obs, bad>>

\* The holder resolves an unknown from its intent's result (rule R5).
Resolve(h, k) ==
    /\ h = head /\ role[h] # "idle" /\ fx[h][k] = "unknown" /\ rint[k] = "ok"
    /\ fx' = [fx EXCEPT ![h][k] = "ok"]
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, lint, rint,
                   q, ansRow, ansOut, served, ok2, carries, pushes, fenced, park, perf,
                   allow, applied, aallow, obs, bad>>

\* The person answers an uncertain outcome. `retry` records it did not
\* happen and plans the same effect under a new key.
PersonResolve(h, k, c) ==
    /\ h = head /\ role[h] \in {"held", "delayed"} /\ fx[h][k] = "unknown"
    /\ c = "retry" => fx[h]["r"] = None
    /\ fx' = [fx EXCEPT ![h][k] = IF c = "happened" THEN "ok" ELSE "failed",
                        ![h]["r"] = IF c = "retry" THEN "planned" ELSE @]
    /\ allow' = IF c = "retry" THEN allow + 1 ELSE allow
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, lint, rint,
                   q, ansRow, ansOut, served, ok2, carries, pushes, fenced, park, perf,
                   applied, aallow, obs, bad>>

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
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, lint,
                   rint, q, ansRow, ansOut, served, ok2, fenced, perf, allow, applied,
                   aallow, obs>>

Newest == CHOOSE c \in carries : \A d \in carries : d.seq <= c.seq

\* The holder parks: on the will-sleep notice it stops acting, and the park
\* records whether anything changed since its own newest carry.
\* Only a host a later force may follow parks. B parks while delayed: that is
\* where its stamp and A's lease can differ (once B holds, A's lease has
\* ended or A parked).
Park(h) ==
    /\ head = h /\ role[h] \in {"held", "delayed"} /\ ~stopped[h]
    /\ h = "A" \/ (h = "B" /\ MaxForces = 2 /\ role[h] = "delayed")
    /\ park' = [rec |-> TRUE, by |-> h,
                clean |-> ~dirty[h] /\ lint[h] = {} /\ Newest.by = h]
    /\ stopped' = [stopped EXCEPT ![h] = TRUE]
    /\ UNCHANGED <<head, prev, role, ended, fseq, tm, due, dueRisk, fx, lint, rint, q,
                   ansRow, ansOut, served, ok2, dirty, carries, pushes, fenced, perf, allow,
                   applied, aallow, obs, bad>>

\* The person forces the mission from the head's holder to the next host.
Force(to) ==
    /\ \/ head = "A" /\ to = "B"
       \/ head = "B" /\ to = "C" /\ role["B"] # "idle" /\ MaxForces = 2
    /\ prev' = prev \o <<head>>
    /\ head' = to
    /\ fenced' = Newest
    /\ UNCHANGED <<role, stopped, ended, fseq, tm, due, dueRisk, fx, lint, rint, q,
                   ansRow, ansOut, served, ok2, dirty, carries, pushes, park, perf, allow,
                   applied, aallow, obs, bad>>

\* Import one row: the carried state, the relay's intent, and the park.
ImportKey(c, k, h) ==
    LET cs == c.fx[k]
        it == rint[k]
        readable == \/ Flaw # "forced_claim_intents"
                    \/ KeyClaim(k, h) = ClaimOf[Last]
        seen == IF readable THEN it ELSE None
        \* The park speaks for the parked host's own tenure only.
        clean == park.rec /\ park.clean
                 /\ (park.by = Last \/ Flaw = "park_speaks_for_all")
    IN CASE seen = "ok" -> "ok"
         [] seen = "open" -> "unknown"
         [] cs = "planned" -> IF clean \/ Flaw = "planned_stays" THEN "planned"
                              ELSE IF Flaw = "drop_planned" THEN None ELSE "unknown"
         [] cs = "started" -> "unknown"
         [] OTHER -> cs

\* The carried rows, with a planned row of another claim re-keyed to h's
\* claim (rule R1). The carry holds at most one planned x row.
ImportFx(c, h) ==
    LET base == [k \in Keys |-> ImportKey(c, k, h)]
        moved == IF Flaw = "keeps_old_key" THEN {}
                 ELSE {k \in XKeys \ {KeyOf[h]} : base[k] = "planned"}
    IN [k \in Keys |-> IF k \in moved THEN None
                       ELSE IF k = KeyOf[h] /\ moved # {} THEN "planned"
                       ELSE base[k]]

Import(h) ==
    /\ head = h /\ role[h] = "idle"
    /\ \E c \in carries :
         /\ \/ c = fenced
            \/ Flaw = "late_carry" /\ c = Newest
            \/ Flaw = "import_older" /\ c.seq < fenced.seq
         /\ LET nf == ImportFx(c, h)
                kept == \E k \in Keys : nf[k] = "planned"
            IN /\ fx' = [fx EXCEPT ![h] = nf]
               \* A row the old holders planned, started, or recorded at the
               \* relay that the import drops (and does not re-key) is lost.
               /\ bad' = bad \cup (IF \E k \in Keys :
                                         /\ nf[k] = None
                                         /\ c.fx[k] # None \/ rint[k] # None
                                         /\ ~(c.fx[k] = "planned" /\ kept)
                                     THEN {"lost"} ELSE {})
                             \cup (IF c # fenced THEN {"unfenced"} ELSE {})
         /\ tm' = [tm EXCEPT ![h] = c.tm]
         /\ q' = [q EXCEPT ![h] = c.q]
         /\ fseq' = [fseq EXCEPT ![h] = c.seq]
    /\ role' = [role EXCEPT ![h] = "delayed"]
    \* The new holder may act on a due timer too: it joins the window.
    /\ dueRisk' = IF due THEN dueRisk \cup {h} ELSE dueRisk
    /\ UNCHANGED <<head, prev, stopped, ended, due, lint, rint, ansRow, ansOut, served,
                   ok2, dirty, carries, pushes, fenced, park, perf, allow, applied, aallow,
                   obs>>

\* The delay has passed: every earlier holder's lease has ended, or that
\* holder parked (rule R2).
Resume(h) ==
    /\ head = h /\ role[h] = "delayed"
    /\ \/ \A p \in Prev : ended[p] \/ Parked(p)
       \/ Flaw = "parked_stamp_all" /\ Parked(Last)
    /\ role' = [role EXCEPT ![h] = "held"]
    /\ UNCHANGED <<head, prev, stopped, ended, fseq, tm, due, dueRisk, fx, lint, rint, q,
                   ansRow, ansOut, served, ok2, dirty, carries, pushes, fenced, park, perf,
                   allow, applied, aallow, obs, bad>>

\* A forced-away host stops acting: it learned of the force (its carried
\* question becomes moved_away) or its lease ran out.
Stop(h) ==
    /\ h \in Prev /\ role[h] # "away"
    /\ stopped' = [stopped EXCEPT ![h] = TRUE]
    /\ role' = [role EXCEPT ![h] = "away"]
    /\ q' = [q EXCEPT ![h] = IF @ = "open" THEN "moved_away" ELSE @]
    /\ UNCHANGED <<head, prev, ended, fseq, tm, due, dueRisk, fx, lint, rint, ansRow,
                   ansOut, served, ok2, dirty, carries, pushes, fenced, park, perf, allow,
                   applied, aallow, obs, bad>>

\* A forced-away host's lease ends; by OneHolder it has stopped.
LeaseEnd(h) ==
    /\ h \in Prev /\ ~ended[h]
    /\ stopped[h] \/ Flaw = "overlap_beyond_lease"
    /\ ended' = [ended EXCEPT ![h] = TRUE]
    /\ UNCHANGED <<head, prev, role, stopped, fseq, tm, due, dueRisk, fx, lint, rint, q,
                   ansRow, ansOut, served, ok2, dirty, carries, pushes, fenced, park, perf,
                   allow, applied, aallow, obs, bad>>

\* The person answers the question (a shared row). Its step is outward or
\* not.
Answer ==
    /\ "answer" \in Parts /\ ~ansRow
    /\ ansRow' = TRUE
    /\ ansOut' \in BOOLEAN
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, lint,
                   rint, q, served, ok2, dirty, carries, pushes, fenced, park, perf, allow,
                   applied, aallow, obs, bad>>

\* The relay serves the answer to the head's holder (its pull cursor passes
\* it). A forced-away host's pull gets the force, and no new entry (rule R4);
\* a parked host pulls nothing.
Serve(h) ==
    /\ ansRow /\ served[h] = -1 /\ h \in Running /\ ~stopped[h]
    /\ h = head \/ Flaw = "serve_after_force"
    /\ served' = [served EXCEPT ![h] = pushes]
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, lint,
                   rint, q, ansRow, ansOut, ok2, dirty, carries, pushes, fenced, park, perf,
                   allow, applied, aallow, obs, bad>>

\* A served answer applies on a host where the question is open; attended,
\* so a delayed holder applies it too (and a forced-away host until it
\* stops). Every host checks as if it holds: a forced-away host does not
\* know yet.
Apply(h) ==
    /\ ansRow /\ served[h] # -1 /\ Attended(h)
    /\ q[h] = "open" \/ (Flaw = "answer_not_open" /\ q[h] = "moved_away")
    /\ ~AnswerRisky(h) \/ "answer" \in ok2[h] \/ Flaw = "answer_trusted"
    /\ q' = [q EXCEPT ![h] = "answered"]
    /\ applied' = IF ansOut THEN applied + 1 ELSE applied
    /\ Commit(h)
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, lint,
                   rint, ansRow, ansOut, served, ok2, carries, pushes, fenced, park, perf,
                   allow, aallow, obs, bad>>

\* Under "answer_not_open" only: a host that learned of the force applies the
\* answer to its moved-away question (an attended act, so not blocked).
ApplyAway(h) ==
    /\ Flaw = "answer_not_open" /\ ansRow /\ served[h] # -1
    /\ role[h] = "away" /\ q[h] = "moved_away"
    /\ q' = [q EXCEPT ![h] = "answered"]
    /\ applied' = IF ansOut THEN applied + 1 ELSE applied
    /\ UNCHANGED <<head, prev, role, stopped, ended, fseq, tm, due, dueRisk, fx, lint,
                   rint, ansRow, ansOut, served, ok2, dirty, carries, pushes, fenced, park,
                   perf, allow, aallow, obs, bad>>

Next ==
    \/ Due \/ Answer
    \/ \E h \in Hosts :
         \/ Fire(h) \/ PushCarry(h) \/ Park(h) \/ Import(h) \/ Resume(h) \/ Stop(h)
         \/ LeaseEnd(h) \/ Serve(h) \/ Apply(h) \/ ApplyAway(h) \/ Force(h)
         \/ RulePlan(h)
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
    /\ \A h \in Hosts : served[h] \in -1..MaxPush

\* (1) x is carried out no more often than once plus the person's explicit
\* retries and run_now confirmations.
NoDoubleEffect ==
    perf <= allow

\* (2) No effect is lost silently: an import never drops a row an old holder
\* planned, started, or recorded at the relay.
NothingLostSilently ==
    "lost" \notin bad

\* (3) A result a host observed is never thrown away: the relay holds it, or
\* a host holds it to report (an intent not yet pushed, or a result report
\* not yet sent).
ResultNotLost ==
    \A k \in obs :
        \/ rint[k] = "ok"
        \/ \E h \in Hosts : fx[h][k] = "ok" /\ (k \in lint[h] \/ rint[k] = "open")

\* (4) The relay accepts nothing a forced-away host writes after the force,
\* except result and late reports.
NoStaleWrite ==
    "stale_write" \notin bad

\* (5) No effect starts under a key of a claim other than its host's.
NoStaleEffect ==
    "stale_effect" \notin bad

\* (6) An outward step on the answer runs at most once plus the person's
\* confirmations.
AnswerOnce ==
    applied <= aallow

\* (7) The new holder imports exactly the carry the force names: no row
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
\* The new holder fires the timer without asking.
WitnessFiresUnasked ==
    ~(head = "B" /\ tm["B"] = "fired" /\ "timer" \notin ok2["B"])
\* A carried planned row imported unknown.
WitnessImportedUnknown ==
    ~(head = "B" /\ fx["B"]["xA"] = "unknown")
\* A carried planned row kept by a clean park, re-keyed and carried out by
\* the new holder.
WitnessRekeyed ==
    ~(head = "B" /\ fx["B"]["xB"] = "ok" /\ tm["B"] = "fired" /\ fx["B"]["xA"] = None
      /\ "timer" \notin ok2["B"] /\ ~ended["A"])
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
\* The outward answer applied on the new holder after the person confirmed it.
WitnessAnswerConfirmed ==
    ~(head # "A" /\ "answer" \in ok2[head] /\ q[head] = "answered" /\ ansOut)
\* A host cut off before it pulled the answer: the new holder applies the
\* outward answer without asking, inside the old holder's lease.
WitnessCutOffAsksNothing ==
    ~(head = "B" /\ q["B"] = "answered" /\ ansOut /\ "answer" \notin ok2["B"]
      /\ served["A"] = -1 /\ ~ended["A"])
\* The old holder pulled the answer, but its step is not outward: the new
\* holder applies it without asking.
WitnessInwardAsksNothing ==
    ~(head = "B" /\ q["B"] = "answered" /\ ~ansOut /\ "answer" \notin ok2["B"]
      /\ served["A"] # -1 /\ ~ended["A"])
\* The old holder was served the answer and parked clean; the fenced carry
\* shows the question open; the new holder applies the outward answer
\* without asking, inside the old holder's lease.
WitnessCleanPark ==
    ~(head = "B" /\ q["B"] = "answered" /\ ansOut /\ "answer" \notin ok2["B"]
      /\ served["A"] # -1 /\ ~ended["A"] /\ fenced.q = "open"
      /\ park.rec /\ park.clean /\ park.by = "A")
=============================================================================
