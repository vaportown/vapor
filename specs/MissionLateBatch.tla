---------------------------- MODULE MissionLateBatch ----------------------------
(*
 * A displaced holder's late reports, as one batch, after a forced move.
 *
 * Host A holds a kept mission (claim 1). Its newest carry holds two planned
 * starts: the outside effect x, and the start of a child session named k.
 * The person forces the mission to host B (claim 2), and may force it again,
 * to host C (claim 3), while A's batch is incomplete. A is cut off: it does
 * not know of the force until a relay route answers it with the notice.
 * Until then it may go on: it starts x, steps on x's result (which plans
 * and starts the dependent effect y), and starts the child, whose start is
 * in flight until the session wrapper starts it or refuses. Before the
 * force it may also push x's intent and result, and it may park.
 *
 * The batch. When A receives the notice it stops stepping and, in the same
 * transaction, builds its late batch for claim 1: an item per effect it
 * started whose result the relay lacks, y's item naming x as the result its
 * step consumed (`consumed_by`). An act in flight then gets an item without
 * a result. A sends the end mark, with the count, when the batch is built,
 * and the items in any order; it may be cut off part-way and resume
 * (sending an item twice changes nothing). The item set is fixed at the
 * mark. An item sent without a result may be given its result once
 * afterwards, by the same device under the same claim, when the act lands;
 * otherwise it is imported as unknown. The relay marks the batch complete
 * only when the number of items it holds matches the end mark's count, and
 * serves it to the head's holder only then, as a whole; a held, incomplete
 * batch is never served. A lone report at the stale claim is refused,
 * `batch_required`, with the notice.
 *
 * The new holder imports the carry (x and the child start as unknown, or x
 * as ok when A pushed its result) and applies a complete batch in one
 * transaction: an item resolves its row, or, when the person resolved the
 * row already, is listed in `claim_fork`. A later result update does the
 * same. On x's result its mission takes an outward step (it plans y) and an
 * inward step (it changes only the mission's own state). It starts the
 * child k again only when no row for that name is unknown.
 *
 * Every relay route a forced-away host can call (a sync pull or wake frame,
 * a row, entry or blob fetch, an answer delivery, a lease renewal, a park, an
 * owned-row push) answers it with the notice only.
 *
 * The rules, as the model has them:
 *   R1 Outside the batch. When the new holder would step on a result that
 *      did not come in the displaced holder's batch (a report that arrived
 *      before the force, or the person's `it_happened`) and that batch is
 *      not complete, an outward step waits for the complete batch or asks
 *      the person (`apply_here`); an inward step proceeds. The wait is
 *      released only when every holder displaced since the fenced carry
 *      has parked clean or delivered its complete batch (one clean park is
 *      not enough after two forces). If a displaced holder never returns,
 *      the person is asked, so nothing waits for ever (liveness, not
 *      checked here).
 *   R2 In flight. The end mark is sent when the batch is built; an item sent
 *      without a result may get its result once afterwards. The relay
 *      checks it: it accepts one update per item, from the device that held
 *      the claim, and refuses a second one or one from another device.
 *   R3 Consumed. What stops the dependent step being planned twice is the
 *      batch's record of the step that consumed x's result. The dependent
 *      effect's own row is a second line of defence, and only as strong as
 *      the kernel's refusal, which holds while a row is unknown.
 *
 * Assumptions, ASSUMED, NOT PROVED:
 *   CarryImport  The carry model's import rules: a carried planned or started
 *                row of an earlier claim imports `unknown` without a clean
 *                park, and the intents of every claim since the fenced carry
 *                are read. The carry model checks both. The liar
 *                "carry_planned_stays" drops it (NoAutoDuplicate fails).
 *   ItemSetFixed The displaced holder steps nothing after it builds its
 *                batch, so the set of items is fixed at the end mark; only
 *                result updates follow. The liar "step_after_batch" drops it
 *                (DependentNoDuplicate fails).
 *   SignedBatch  The relay accepts a batch, or a result update, for a claim
 *                only from the device that held it, as the design says. The
 *                liar "unsigned_batch" drops it: an empty batch for claim 1
 *                from another device completes (DependentNoDuplicate fails).
 * The lease model's OneHolder is not needed in this module: every outward
 * step of the new holder on what the old holder may have done waits for its
 * complete batch, a clean park, or the person.
 *
 * Guards checked by their ghosts only. In this shape these relay and holder
 * rules prevent no harm a semantic property sees, so their liars fail only
 * the ghost: `batch_required` for a lone report (BatchAtomic's liar
 * "lone_report_accepted": R1 already holds any outward step on a result
 * from outside the batch), and NoticeOnly's route liars (here the only harm
 * is liveness, as the old host never learns of the force; the answer applied
 * twice is checked in the carry model by its serve_after_force liar). The
 * end mark's count and early resolution are checked by real properties as
 * well: "no_count_check" and "resolve_from_held" also fail ResultNotLost,
 * since items that arrive after the holder applied are never applied. The
 * relay's refusal of an update for an item that already had a result is
 * defence only: such an update reaches a row that is no longer unknown, so
 * it goes to claim_fork.
 *
 * Known surviving mutants, each passing every configuration:
 *   - The own-row guard dropped, with `consumed_by` kept: rule R3 makes
 *     `consumed_by` the stop; the row is defence.
 *   - A complete batch with no item for a carried planned start read as
 *     "never started" (the row set failed): sound here, since the old host
 *     stops at the notice and a start in flight always has an item. A
 *     complete batch from every displaced holder proves absence, so the
 *     design could resolve such a row by itself; that is a product choice.
 *   - A step on an updated x despite `consumed_by`: equivalent, since an
 *     item in flight at the notice was never stepped on.
 *
 * Limits: one dependent pair and one child; the inward step is checked with
 * one force only; A's park and B's acts under two forces are checked in
 * MissionLateBatchRelease.cfg, without the child; B releases a wait only by
 * its batch (it does not park); A is the only displaced holder
 * that acted (after a second force, B is forced away before it acts
 * unattended, so its own batch is empty and is not modelled); the end
 * mark's hash is not modelled (items are not altered); a prompt reference
 * and `served_unconsumed` items are not modelled; a serve racing the force
 * is covered by the carry model, whose relay records a serve and checks the
 * head in one step (the chain's one serialized writer); resolving a row is
 * liveness.
 *
 * `Flaw` selects a configuration:
 *   "none"                  the design with the rules above
 *   "apply_per_item"        the new holder applies a complete batch item by
 *                           item, with steps between
 *   "lone_report_accepted"  the relay accepts a lone report at the stale
 *                           claim and serves it
 *   "step_on_import"        an outward step on a result from outside the
 *                           batch runs without the batch (R1)
 *   "park_releases_unclean" any park releases the wait of R1, clean or not
 *   "first_park_releases"   the first displaced holder's clean park releases
 *                           the wait, whatever later holders did
 *   "second_update"         the relay accepts a second result update
 *   "foreign_update"        the relay accepts a result update from another
 *                           device
 *   "no_consumed_by"        the new holder ignores `consumed_by` (R3)
 *   "resolve_from_held"     the new holder applies a held, incomplete batch
 *   "no_count_check"        the relay completes a batch on its end mark
 *                           without checking the count
 *   "forced_claim_only"     after a second force, the holder applies only the
 *                           forced claim's batch
 *   "fork_dropped"          an item for a row the person resolved is dropped,
 *                           not listed in claim_fork
 *   "abandoned_lands"       an act in flight is abandoned with its item sent
 *                           without a result, and no update follows, yet the
 *                           act lands (the rule before R2)
 *   "no_name_widening"      the new holder starts the child k while A's start
 *                           of it is unknown
 *   "inflight_as_failed"    the batch reports a start in flight as failed
 *   "carry_planned_stays"   CarryImport dropped
 *   "step_after_batch"      ItemSetFixed dropped
 *   "unsigned_batch"        SignedBatch dropped
 *   "serve_pull", "serve_fetch", "serve_answer", "serve_heads", "serve_park"
 *                           the route class named serves a forced-away host
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxForces, \* 1 or 2
    BActs,     \* after a second force, B may act and A may park first
    WithChild, \* the child start is in the model
    Flaw

Effects == {"x", "y", "ch"}
Holders == {"B", "C"}
Routes == {"pull", "fetch", "answer", "heads", "park", "push"}
OkX == {"okI", "okP", "okB", "okL"}  \* x's result: imported, person, batch, lone
Outside == {"okI", "okP", "okL"}     \* a result that did not come in the batch

VARIABLES
    head,      \* the holder the relay names
    knows,     \* A received the notice
    parked,    \* A parked before the force
    pclean,    \* its park was clean (unsynced: 0, at the carry's revision)
    aX,        \* x on A: "planned", "started", "ok"
    aY,        \* y on A: "none", "started", "ok"
    aCh,       \* the child start on A: "planned", "flying", "ok", "failed"
    relX,      \* x's intent at the relay, pushed before the force: "none", "open", "ok"
    bI,        \* A's batch items: per effect "none", "ok", "failed", "open" (no result)
    updA,      \* A's result update per item: "none", "ready", "sent"
    held,      \* items the relay holds
    endCnt,    \* the end mark's count at the relay, or -1
    complete,  \* the relay marked the batch complete
    forged,    \* an unsigned batch completed (liar only)
    lone,      \* lone reports the relay accepted (liar only)
    relU,      \* the relay's one accepted result update per item: "none" or the outcome
    bDone,     \* after a second force: B's batch for claim 2 is complete
    bY,        \* B's batch holds y, which B ran (x consumed under claim 2)
    bApp,      \* C applied B's batch
    bCons,     \* C learned from it that B consumed x
    imported,  \* per holder
    row,       \* per holder, per effect
    cons,      \* per holder: the batch marks x consumed
    applied,   \* per holder: it applied the batch
    seen,      \* per holder: items and updates that resolved a row
    fork,      \* per holder: items and updates listed in claim_fork
    ua,        \* per holder: result updates applied
    ok2,       \* per holder: the person's apply_here on the outward step
    inw,       \* per holder: the inward step on x's result ran
    perf,      \* ghost: per effect, times carried out
    allow,     \* ghost: per effect, 1 + the person's allowances
    obs,       \* ghost: effects whose outcome A observed
    pf,        \* ghost: the second force came while the batch was incomplete
    bad

vars == <<head, knows, parked, pclean, aX, aY, aCh, relX, bI, updA, held, endCnt,
          complete, forged, lone, relU, bDone, bY, bApp, bCons, imported, row, cons, applied, seen, fork, ua, ok2, inw,
          perf, allow, obs, pf, bad>>

aV == <<knows, parked, pclean, aX, aY, aCh, relX, bI, updA>>
holderV == <<imported, row, cons, applied, seen, fork, ua, ok2, inw>>
\* (B's batch, after a second force, and C's use of it, are kept here too.)
relayV == <<held, endCnt, complete, forged, lone, relU, bDone, bY, bApp, bCons>>
ghostV == <<perf, allow, obs, pf, bad>>

Init ==
    /\ head = "A" /\ knows = FALSE /\ parked = FALSE /\ pclean = FALSE
    /\ aX = "planned" /\ aY = "none" /\ aCh = "planned" /\ relX = "none"
    /\ bI = [e \in Effects |-> "none"]
    /\ updA = [e \in Effects |-> "none"]
    /\ relU = [e \in Effects |-> "none"]
    /\ bDone = FALSE /\ bY = FALSE /\ bApp = FALSE /\ bCons = FALSE
    /\ held = {} /\ endCnt = -1 /\ complete = FALSE /\ forged = FALSE /\ lone = {}
    /\ imported = [h \in Holders |-> FALSE]
    /\ row = [h \in Holders |-> [e \in Effects |-> "none"]]
    /\ cons = [h \in Holders |-> FALSE]
    /\ applied = [h \in Holders |-> FALSE]
    /\ seen = [h \in Holders |-> {}]
    /\ fork = [h \in Holders |-> {}]
    /\ ua = [h \in Holders |-> {}]
    /\ ok2 = [h \in Holders |-> FALSE]
    /\ inw = [h \in Holders |-> FALSE]
    /\ perf = [e \in Effects |-> 0]
    /\ allow = [e \in Effects |-> 1]
    /\ obs = {} /\ pf = FALSE /\ bad = {}

Items == {e \in Effects : bI[e] # "none"}
TrulyComplete == knows /\ endCnt >= 0 /\ held = Items
\* A holder acting unattended. After a second force, B is forced away before
\* it acts unattended (a limit).
Acts(h) == head = h /\ imported[h] /\ (MaxForces = 1 \/ h = "C" \/ BActs)
\* What the holder knows of A's batch, when it is not all of it.
Partial(h) ==
    LET k == seen[h] \cup fork[h] \cup lone IN k # {} /\ ~(Items \subseteq k)
\* A acting before it knows of the force.
AActs == ~knows /\ ~parked

-----------------------------------------------------------------------------
\* A.

AStartX ==
    /\ AActs /\ aX = "planned"
    /\ aX' = "started"
    /\ UNCHANGED <<head, knows, parked, pclean, aY, aCh, relX, bI, updA>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* An effect started lands: x, y, or the child start. After the notice an
\* act in flight lands as before; when its item went without a result, A holds
\* the result for its one update (rule R2).
Land(e, out) ==
    /\ \/ e = "x" /\ aX = "started" /\ out = "ok" /\ aX' = "ok" /\ UNCHANGED <<aY, aCh>>
       \/ e = "y" /\ aY = "started" /\ out = "ok" /\ aY' = "ok" /\ UNCHANGED <<aX, aCh>>
       \/ e = "ch" /\ aCh = "flying" /\ out \in {"ok", "failed"} /\ aCh' = out
          /\ UNCHANGED <<aX, aY>>
    /\ perf' = IF out = "ok" THEN [perf EXCEPT ![e] = @ + 1] ELSE perf
    /\ obs' = obs \cup {e}
    /\ updA' = IF knows /\ bI[e] = "open" /\ Flaw # "abandoned_lands"
               THEN [updA EXCEPT ![e] = "ready"] ELSE updA
    /\ UNCHANGED <<head, knows, parked, pclean, relX, bI, allow, pf, bad>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV

\* Before the force, A pushes x's intent (with its result if known).
APushX ==
    /\ head = "A" /\ AActs /\ aX \in {"started", "ok"}
    /\ relX' = IF aX = "ok" THEN "ok" ELSE "open"
    /\ relX' # relX
    /\ UNCHANGED <<head, knows, parked, pclean, aX, aY, aCh, bI, updA>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* A steps on x's result: its rule plans y, and y starts.
AStepX ==
    /\ AActs \/ (knows /\ Flaw = "step_after_batch")
    /\ aX = "ok" /\ aY = "none"
    /\ aY' = "started"
    /\ UNCHANGED <<head, knows, parked, pclean, aX, aCh, relX, bI, updA>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* A's step starts the child k: the start is in flight at the wrapper.
AStartCh ==
    /\ AActs /\ aCh = "planned" /\ WithChild
    /\ aCh' = "flying"
    /\ UNCHANGED <<head, knows, parked, pclean, aX, aY, relX, bI, updA>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* A parks before the force. The park is clean when nothing is unsynced and
\* A stepped nothing after its carry (its carry is pushed at the park).
APark ==
    /\ head = "A" /\ AActs /\ (MaxForces = 1 \/ BActs)
    /\ parked' = TRUE
    /\ pclean' = (aY = "none" /\ aCh = "planned"
                  /\ (aX = "planned" \/ (aX = "ok" /\ relX = "ok")))
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, updA>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* An item's value at the notice.
ItemAt(e) ==
    CASE e = "x" -> IF aX = "planned" \/ relX = "ok" THEN "none"
                    ELSE IF aX = "ok" THEN "ok" ELSE "open"
      [] e = "y" -> CASE aY = "none" -> "none" [] aY = "ok" -> "ok" [] OTHER -> "open"
      [] OTHER -> CASE aCh = "planned" -> "none"
                    [] aCh = "flying" -> IF Flaw = "inflight_as_failed" THEN "failed" ELSE "open"
                    [] OTHER -> aCh

\* A forced-away host calls a relay route and gets the notice: it stops
\* stepping and builds its batch, in one transaction. Under a "serve_" liar
\* the route serves it instead; under "lone_report_accepted" a push of x's
\* result is accepted alone.
Notice(r) ==
    /\ head # "A" /\ ~knows
    /\ IF \/ r = "pull" /\ Flaw = "serve_pull"
          \/ r = "fetch" /\ Flaw = "serve_fetch"
          \/ r = "answer" /\ Flaw = "serve_answer"
          \/ r = "heads" /\ Flaw = "serve_heads"
          \/ r = "park" /\ Flaw = "serve_park"
       THEN /\ bad' = bad \cup {"served"}
            /\ UNCHANGED <<knows, bI, lone, row>>
       ELSE IF r = "push" /\ Flaw = "lone_report_accepted" /\ aX = "ok" /\ "x" \notin lone
       THEN /\ bad' = bad \cup {"served"}
            /\ lone' = {"x"}
            /\ row' = [h \in Holders |-> IF head = h /\ row[h]["x"] = "unknown"
                                         THEN [row[h] EXCEPT !["x"] = "okL"] ELSE row[h]]
            /\ UNCHANGED <<knows, bI>>
       ELSE /\ knows' = TRUE
            /\ bI' = [e \in Effects |-> ItemAt(e)]
            /\ UNCHANGED <<bad, lone, row>>
    /\ UNCHANGED <<head, parked, pclean, aX, aY, aCh, relX, updA, held, endCnt, complete,
                   forged, relU, bDone, bY, bApp, bCons, imported, cons, applied, seen, fork,
                   ua, ok2, inw, perf, allow,
                   obs, pf>>

SendItem(e) ==
    /\ knows /\ bI[e] # "none" /\ e \notin held
    /\ held' = held \cup {e}
    /\ UNCHANGED <<head, endCnt, complete, forged, lone, relU, bDone, bY, bApp, bCons>>
    /\ UNCHANGED aV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* The end mark, with the count, sent when the batch is built (rule R2).
SendEnd ==
    /\ knows /\ endCnt = -1
    /\ endCnt' = Cardinality(Items)
    /\ UNCHANGED <<head, held, complete, forged, lone, relU, bDone, bY, bApp, bCons>>
    /\ UNCHANGED aV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* An item's one result update, from the same device under the same claim.
\* The relay accepts one update per item, only from that device under that
\* claim, and only for an item sent without a result.
SendUpdate(e) ==
    /\ updA[e] = "ready" /\ relU[e] = "none" /\ bI[e] = "open"
    /\ updA' = [updA EXCEPT ![e] = "sent"]
    /\ relU' = [relU EXCEPT ![e] = CASE e = "x" -> aX [] e = "y" -> aY [] OTHER -> aCh]
    /\ UNCHANGED <<head, knows, parked, pclean, aX, aY, aCh, relX, bI>>
    /\ UNCHANGED <<held, endCnt, complete, forged, lone, bDone, bY, bApp, bCons>>
    /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* Under "second_update": the relay accepts a second update for the child
\* start, with the other outcome. Under "foreign_update": it accepts one from
\* another device, reporting the start failed.
BadUpdate ==
    /\ \/ Flaw = "second_update" /\ relU["ch"] \in {"ok", "failed"}
          /\ relU' = [relU EXCEPT !["ch"] = IF @ = "ok" THEN "failed" ELSE "ok"]
       \/ Flaw = "foreign_update" /\ bI["ch"] = "open" /\ relU["ch"] = "none"
          /\ relU' = [relU EXCEPT !["ch"] = "failed"]
    /\ UNCHANGED <<head, held, endCnt, complete, forged, lone, bDone, bY, bApp, bCons>>
    /\ UNCHANGED aV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* After a second force, B's batch for claim 2 completes (built at its
\* notice; it holds y when B ran it, with x consumed under claim 2).
BBatch ==
    /\ MaxForces = 2 /\ head = "C" /\ imported["B"] /\ ~bDone
    /\ bDone' = TRUE /\ bY' = (row["B"]["y"] = "done")
    /\ UNCHANGED <<head, held, endCnt, complete, forged, lone, relU, bApp, bCons>>
    /\ UNCHANGED aV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* C applies B's complete batch in one transaction.
ApplyB ==
    /\ head = "C" /\ imported["C"] /\ bDone /\ ~bApp
    /\ bApp' = TRUE /\ bCons' = bY
    /\ row' = IF bY /\ row["C"]["y"] \in {"none", "unknown"}
              THEN [row EXCEPT !["C"]["y"] = "ok"] ELSE row
    /\ UNCHANGED <<head, held, endCnt, complete, forged, lone, relU, bDone, bY>>
    /\ UNCHANGED <<imported, cons, applied, seen, fork, ua, ok2, inw>>
    /\ UNCHANGED aV /\ UNCHANGED ghostV

\* The relay completes the batch when the items it holds match the count.
Complete ==
    /\ endCnt >= 0 /\ ~complete
    /\ Cardinality(held) = endCnt \/ Flaw = "no_count_check"
    /\ complete' = TRUE
    /\ UNCHANGED <<head, held, endCnt, forged, lone, relU, bDone, bY, bApp, bCons>>
    /\ UNCHANGED aV /\ UNCHANGED holderV /\ UNCHANGED ghostV

\* Under "unsigned_batch" only: another device's empty batch for claim 1.
Forge ==
    /\ Flaw = "unsigned_batch" /\ head # "A" /\ ~complete
    /\ complete' = TRUE /\ forged' = TRUE
    /\ UNCHANGED <<head, held, endCnt, lone, relU, bDone, bY, bApp, bCons>>
    /\ UNCHANGED aV /\ UNCHANGED holderV /\ UNCHANGED ghostV

-----------------------------------------------------------------------------
\* The forces and the new holders.

Force(to) ==
    /\ \/ head = "A" /\ to = "B"
       \/ head = "B" /\ to = "C" /\ imported["B"] /\ MaxForces = 2
    /\ head' = to
    /\ pf' = (pf \/ (to = "C" /\ held # {} /\ ~complete))
    /\ UNCHANGED <<perf, allow, obs, bad>>
    /\ UNCHANGED aV /\ UNCHANGED relayV /\ UNCHANGED holderV

\* The carry holds x and the child start planned; the relay holds x's intent
\* if A pushed it (CarryImport).
Import(h) ==
    /\ head = h /\ ~imported[h]
    /\ imported' = [imported EXCEPT ![h] = TRUE]
    /\ row' = [row EXCEPT ![h] =
                 [x |-> CASE relX = "ok" -> "okI"
                          [] relX = "none" /\ Flaw = "carry_planned_stays" -> "planned"
                          [] OTHER -> "unknown",
                  y |-> "none",
                  ch |-> CASE ~WithChild -> "none"
                           [] Flaw = "carry_planned_stays" -> "planned"
                           [] OTHER -> "unknown"]]
    /\ UNCHANGED <<head, cons, applied, seen, fork, ua, ok2, inw>>
    /\ UNCHANGED aV /\ UNCHANGED relayV /\ UNCHANGED ghostV

\* The row an item, or a result update, gives.
RowOf(e, v) ==
    CASE v = "open" -> "unknown"
      [] e = "x" -> "okB"
      [] OTHER -> v

Fresh(h, e) == row[h][e] \in {"none", "unknown"}

\* The holder applies a batch the relay serves, in one transaction.
ApplyBatch(h) ==
    /\ head = h /\ imported[h] /\ ~applied[h] /\ Flaw # "apply_per_item"
    /\ complete \/ (Flaw = "resolve_from_held" /\ held # {})
    /\ LET src == IF forged THEN {} ELSE held
           its == IF Flaw = "forced_claim_only" /\ h = "C" THEN {} ELSE src
           res == {e \in its : Fresh(h, e)}
       IN /\ row' = [row EXCEPT ![h] = [e \in Effects |->
                       IF e \in res THEN RowOf(e, bI[e]) ELSE row[h][e]]]
          /\ seen' = [seen EXCEPT ![h] = res]
          /\ fork' = [fork EXCEPT ![h] = IF Flaw = "fork_dropped" THEN {} ELSE its \ res]
          /\ cons' = [cons EXCEPT ![h] = "y" \in its]
          /\ bad' = IF its # {} /\ ~TrulyComplete THEN bad \cup {"incomplete"} ELSE bad
    /\ applied' = [applied EXCEPT ![h] = TRUE]
    /\ UNCHANGED <<head, imported, ua, ok2, inw, perf, allow, obs, pf>>
    /\ UNCHANGED aV /\ UNCHANGED relayV

\* Under "apply_per_item" only: one item per transaction.
ApplyItem(h, e) ==
    /\ Flaw = "apply_per_item"
    /\ head = h /\ imported[h] /\ complete /\ e \in held \ (seen[h] \cup fork[h])
    /\ IF Fresh(h, e)
       THEN /\ row' = [row EXCEPT ![h][e] = RowOf(e, bI[e])]
            /\ seen' = [seen EXCEPT ![h] = @ \cup {e}]
            /\ UNCHANGED fork
       ELSE /\ fork' = [fork EXCEPT ![h] = @ \cup {e}]
            /\ UNCHANGED <<row, seen>>
    /\ cons' = IF e = "y" THEN [cons EXCEPT ![h] = TRUE] ELSE cons
    /\ applied' = [applied EXCEPT ![h] = held \subseteq (seen'[h] \cup fork'[h])]
    /\ UNCHANGED <<head, imported, ua, ok2, inw, perf, allow, obs, pf, bad>>
    /\ UNCHANGED aV /\ UNCHANGED relayV

\* A result update the relay accepted, applied after the batch: it resolves
\* the unknown row, or is listed in claim_fork.
ApplyUpdate(h, e) ==
    /\ head = h /\ applied[h] /\ relU[e] # "none" /\ e \notin ua[h] /\ ~forged
    /\ LET v == relU[e]
       IN IF row[h][e] = "unknown"
          THEN /\ row' = [row EXCEPT ![h][e] = RowOf(e, v)]
               /\ UNCHANGED fork
          ELSE /\ fork' = [fork EXCEPT ![h] = @ \cup {e}]
               /\ UNCHANGED row
    /\ ua' = [ua EXCEPT ![h] = @ \cup {e}]
    /\ UNCHANGED <<head, imported, cons, applied, seen, ok2, inw, perf, allow, obs, pf, bad>>
    /\ UNCHANGED aV /\ UNCHANGED relayV

\* Every holder displaced since the fenced carry has parked clean or
\* delivered its complete batch, which does not mark x consumed (rules R1,
\* R3). B delivers only its batch here (it does not park).
ClearA(h) ==
    \/ pclean
    \/ Flaw = "park_releases_unclean" /\ parked
    \/ applied[h] /\ (~cons[h] \/ Flaw = "no_consumed_by")
ClearB == bApp /\ (~bCons \/ Flaw = "no_consumed_by")
Released(h) == ClearA(h) /\ (h = "C" => ClearB)

\* The holder's outward step on x's result: it plans y, and y is carried
\* out. Rule R1 holds it on a result from outside the batch until the
\* complete batch, a clean park, or the person's apply_here; rule R3 holds
\* it on a result the batch marks consumed. The kernel refuses it while a
\* row for y is unknown.
StepY(h) ==
    /\ Acts(h) /\ row[h]["x"] \in OkX /\ row[h]["y"] \notin {"unknown", "done"}
    /\ \/ ok2[h]
       \/ Released(h)
       \/ row[h]["x"] \in Outside /\ Flaw = "step_on_import"
       \/ Flaw = "first_park_releases" /\ pclean
    /\ row' = [row EXCEPT ![h]["y"] = "done"]
    /\ perf' = [perf EXCEPT !["y"] = @ + 1]
    /\ bad' = IF Partial(h) THEN bad \cup {"partial"} ELSE bad
    /\ UNCHANGED <<head, imported, cons, applied, seen, fork, ua, ok2, inw, allow, obs, pf>>
    /\ UNCHANGED aV /\ UNCHANGED relayV

\* The inward step on x's result proceeds at once (rule R1).
InwardStep(h) ==
    /\ Acts(h) /\ row[h]["x"] \in OkX /\ ~inw[h] /\ MaxForces = 1
    /\ inw' = [inw EXCEPT ![h] = TRUE]
    /\ UNCHANGED <<head, imported, row, cons, applied, seen, fork, ua, ok2>>
    /\ UNCHANGED aV /\ UNCHANGED relayV /\ UNCHANGED ghostV

\* The holder starts the child k: only when no row for the name is unknown
\* (the widened refusal), or a planned start under "carry_planned_stays".
StartChild(h) ==
    /\ Acts(h)
    /\ \/ row[h]["ch"] \in {"failed", "planned"}
       \/ row[h]["ch"] = "unknown" /\ Flaw = "no_name_widening"
    /\ row' = [row EXCEPT ![h]["ch"] = "mine"]
    /\ perf' = [perf EXCEPT !["ch"] = @ + 1]
    /\ bad' = IF row[h]["ch"] = "unknown" THEN bad \cup {"name_reused"} ELSE bad
    /\ UNCHANGED <<head, imported, cons, applied, seen, fork, ua, ok2, inw, allow, obs, pf>>
    /\ UNCHANGED aV /\ UNCHANGED relayV

\* Under "carry_planned_stays" only: x imported planned is started again.
StartX(h) ==
    /\ Acts(h) /\ row[h]["x"] = "planned"
    /\ row' = [row EXCEPT ![h]["x"] = "okB"]
    /\ perf' = [perf EXCEPT !["x"] = @ + 1]
    /\ UNCHANGED <<head, imported, cons, applied, seen, fork, ua, ok2, inw, allow, obs, pf,
                   bad>>
    /\ UNCHANGED aV /\ UNCHANGED relayV

\* The person resolves an unknown row. `it_did_not` on the child start lets
\* the holder start it again.
Person(h, e, c) ==
    /\ head = h /\ imported[h] /\ e \in {"x", "ch"} /\ row[h][e] = "unknown"
    /\ row' = [row EXCEPT ![h][e] = IF c = "happened" THEN (IF e = "x" THEN "okP" ELSE "ok")
                                    ELSE "failed"]
    /\ allow' = IF e = "ch" /\ c = "did_not" THEN [allow EXCEPT !["ch"] = @ + 1] ELSE allow
    /\ UNCHANGED <<head, imported, cons, applied, seen, fork, ua, ok2, inw, perf, obs, pf,
                   bad>>
    /\ UNCHANGED aV /\ UNCHANGED relayV

\* The person's apply_here on the outward step on x's result.
ApplyHere(h) ==
    /\ head = h /\ imported[h] /\ row[h]["x"] \in OkX /\ row[h]["y"] = "none" /\ ~ok2[h]
    /\ ok2' = [ok2 EXCEPT ![h] = TRUE]
    /\ allow' = [allow EXCEPT !["y"] = @ + 1]
    /\ UNCHANGED <<head, imported, row, cons, applied, seen, fork, ua, inw, perf, obs, pf,
                   bad>>
    /\ UNCHANGED aV /\ UNCHANGED relayV

Next ==
    \/ AStartX \/ APushX \/ AStepX \/ AStartCh \/ APark \/ SendEnd \/ Complete \/ Forge
    \/ BadUpdate \/ BBatch \/ ApplyB
    \/ \E e \in Effects : \/ SendItem(e) \/ SendUpdate(e)
                          \/ \E o \in {"ok", "failed"} : Land(e, o)
    \/ \E r \in Routes : Notice(r)
    \/ \E h \in Holders :
         \/ Force(h) \/ Import(h) \/ ApplyBatch(h) \/ StepY(h) \/ InwardStep(h)
         \/ StartChild(h) \/ StartX(h) \/ ApplyHere(h)
         \/ \E e \in Effects : \/ ApplyItem(h, e) \/ ApplyUpdate(h, e)
                               \/ \E c \in {"happened", "did_not"} : Person(h, e, c)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Properties

TypeOK ==
    /\ head \in {"A"} \cup Holders
    /\ held \subseteq Effects
    /\ endCnt \in -1..3

\* (1) No step of the new holder sees part of a displaced holder's batch.
BatchAtomic == "partial" \notin bad

\* (2) The new holder does not carry out y again without the person.
DependentNoDuplicate == perf["y"] <= allow["y"]

\* (3) No item of an incomplete batch resolves a row or reaches a step.
IncompleteHeld == "incomplete" \notin bad

\* (4) An outcome A observed stays with A until it is in its batch or its
\* result update, or is at the relay; every item the relay holds for a
\* holder that applied the batch resolved its row or is listed in
\* claim_fork.
ResultNotLost ==
    /\ \A e \in obs : \/ ~knows
                      \/ bI[e] \in {"ok", "failed"}
                      \/ updA[e] \in {"ready", "sent"}
                      \/ (e = "x" /\ relX = "ok")
    /\ \A h \in Holders : applied[h] /\ ~forged => held \subseteq seen[h] \cup fork[h]

\* (5) A start in flight imports unknown, and the child's name is not used
\* again while a row for it is unknown: the child starts at most once plus
\* the person's it_did_not.
ChildStartBlocked == "name_reused" \notin bad /\ perf["ch"] <= allow["ch"]

\* (6) A forced-away host gets only the notice, on every route (a guard).
NoticeOnly == "served" \notin bad

\* (7) The carry model's property, here for x: no automatic duplicate.
NoAutoDuplicate == perf["x"] <= allow["x"]

\* Witnesses: each must be violated, showing the run it names is reachable.
\* A three-item batch applied at once.
WitnessBatchApplied ==
    ~(applied["B"] /\ seen["B"] = Effects /\ cons["B"])
\* A never stepped on x; its complete batch shows so, and B runs y.
WitnessDependentRuns ==
    ~(row["B"]["y"] = "done" /\ aY = "none" /\ applied["B"] /\ ~ok2["B"])
\* A result from outside the batch: the person is asked, and y runs on
\* apply_here before the batch.
WitnessImportedAsks ==
    ~(row["B"]["x"] = "okI" /\ ok2["B"] /\ row["B"]["y"] = "done" /\ ~applied["B"])
\* An inward step on a result from outside the batch proceeds before it.
WitnessInwardProceeds ==
    ~(inw["B"] /\ row["B"]["x"] \in Outside /\ ~applied["B"] /\ ~ok2["B"])
\* A clean park releases the outward step before the batch.
WitnessCleanParkReleases ==
    ~(pclean /\ row["B"]["y"] = "done" /\ row["B"]["x"] = "okI" /\ ~applied["B"]
      /\ ~ok2["B"])
\* A's batch cut off part-way, a second force, then completed and applied
\* by C.
WitnessResentAfterForce ==
    ~(pf /\ applied["C"] /\ Effects \subseteq seen["C"] \cup fork["C"])
\* The person resolved x before the batch came; the item is listed in
\* claim_fork.
WitnessForkListed ==
    ~("x" \in fork["B"] /\ row["B"]["x"] = "okP")
\* A start in flight at the end mark lands; its result update resolves the
\* row after the batch was applied.
WitnessUpdateAfterMark ==
    ~(bI["ch"] = "open" /\ endCnt >= 0 /\ "ch" \in ua["B"] /\ row["B"]["ch"] = "ok")
\* The wrapper refused the start; the batch says so, and B starts the child.
WitnessChildRestarted ==
    ~(aCh = "failed" /\ row["B"]["ch"] = "mine")
\* After two forces, A parked clean and B's batch shows x not consumed: C's
\* outward step on a result from outside the batch is released.
WitnessReleaseTwoForces ==
    ~(pclean /\ bApp /\ ~bCons /\ row["C"]["y"] = "done" /\ ~ok2["C"]
      /\ row["C"]["x"] \in Outside /\ ~applied["C"])
\* A learns of the force from a route and its batch completes.
WitnessNotice ==
    ~(knows /\ complete /\ Items # {})
=============================================================================
