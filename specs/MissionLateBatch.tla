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
 * in flight until the session wrapper starts it or refuses.
 *
 * The batch. When A receives the notice it stops stepping and, in the same
 * transaction, builds its late batch for claim 1: an item per effect it
 * started whose result the relay lacks, y's item naming x as the result its
 * step consumed. It sends the items in any order and may be cut off part-way
 * and resume (sending an item twice changes nothing). Then it sends the end
 * mark, with the count. The relay marks the batch complete only when the
 * items it holds match the count, and serves it to the head's holder only
 * then, as a whole; a held, incomplete batch is never served. A lone report
 * at the stale claim is refused, `batch_required`, with the notice.
 *
 * The new holder imports the carry (x and the child start as unknown) and
 * applies a complete batch in one transaction: an item resolves its row, or,
 * when the person resolved the row already, is listed in `claim_fork`. Its
 * mission's rule plans y on x's result. It starts the child k again only
 * when no row for that name is unknown.
 *
 * Every relay route a forced-away host can call (a sync pull or wake frame,
 * a row, entry or blob fetch, an answer delivery, a lease renewal, a park, an
 * owned-row push) answers it with the notice only.
 *
 * Assumptions, ASSUMED, NOT PROVED:
 *   CarryImport  The carry model's import rules: a carried planned or started
 *                row of an earlier claim imports `unknown` (there is no
 *                clean park here: A is cut off), and the intents of every
 *                claim since the fenced carry are read. The liar
 *                "carry_planned_stays" drops it (NoAutoDuplicate fails).
 *   BatchFixed   The displaced holder steps nothing after it builds its
 *                batch. The liar "step_after_batch" drops it
 *                (DependentNoDuplicate fails).
 *   SignedBatch  The relay accepts a batch for a claim only from the device
 *                that held it. The liar "unsigned_batch" drops it: an empty
 *                batch for claim 1 from another device completes
 *                (DependentNoDuplicate fails).
 * An act in flight lands or is abandoned within the act bound (the lease
 * model); that is liveness here, so it has no liar. The lease model's
 * OneHolder is not needed in this module: every step of the new holder on
 * what the old holder may have done waits for its complete batch or for the
 * person.
 *
 * Rules the design leaves open, modelled here as PROPOSED:
 *   P1 A step of the new holder on the result of an effect started under an
 *      earlier claim waits for that claim's complete batch, which shows
 *      whether the old holder consumed it, or asks the person when the step
 *      is outward. This covers a result imported from the relay (reported
 *      before the force, so not in the batch) and one the person gave
 *      (`it_happened`). The design asks only about results marked consumed
 *      in a batch and served entries; neither covers these two.
 *   P2 The end mark is sent only after every act in flight at the notice
 *      has landed or been abandoned, and the item for it carries the
 *      outcome. The design builds the batch once, in the transaction that
 *      sets `lost`, and leaves a result that lands after that undefined.
 *
 * Limits: one dependent pair and one child; A is the only displaced holder
 * that acted (after a second force, B is forced away before it acts
 * unattended, so its own batch is empty and is not modelled); the end
 * mark's hash is not modelled (items are not altered); resolving a row from
 * a complete batch is liveness.
 *
 * Known surviving mutants: the new holder ignoring the batch's mark that x
 * was consumed, and, separately, planning y while the batch's row for y
 * exists. The two arrive in the same batch and each stops the step alone,
 * so dropping either one passes. The mark matters on its own for a step
 * that reaches no effect row (a prompt to a child), which this module does
 * not model.
 *
 * `Flaw` selects a configuration:
 *   "none"                 the design with the proposed rules
 *   "apply_per_item"       the new holder applies a complete batch item by
 *                          item, with steps between
 *   "lone_report_accepted" the relay accepts a lone report at the stale
 *                          claim and serves it
 *   "step_on_import"       the new holder steps on an imported or
 *                          person-given result without the batch (P1)
 *   "resolve_from_held"    the new holder applies a held, incomplete batch
 *   "no_count_check"       the relay completes a batch on its end mark
 *                          without checking the count
 *   "forced_claim_only"    after a second force, the holder applies only the
 *                          forced claim's batch
 *   "fork_dropped"         an item for a row the person resolved is dropped,
 *                          not listed in claim_fork
 *   "end_at_build"         the end mark is sent at the notice, with acts in
 *                          flight (P2)
 *   "no_name_widening"     the new holder starts the child k while A's start
 *                          of it is unknown
 *   "inflight_as_failed"   the batch reports a start in flight as failed
 *   "carry_planned_stays"  CarryImport dropped
 *   "step_after_batch"     BatchFixed dropped
 *   "unsigned_batch"       SignedBatch dropped
 *   "serve_pull", "serve_fetch", "serve_answer", "serve_heads", "serve_park"
 *                          the route class named serves a forced-away host
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxForces, \* 1 or 2
    Flaw

Effects == {"x", "y", "ch"}
Holders == {"B", "C"}
Routes == {"pull", "fetch", "answer", "heads", "park", "push"}
OkX == {"okI", "okP", "okB", "okL"}  \* x's result: imported, person, batch, lone

VARIABLES
    head,      \* the holder the relay names
    knows,     \* A received the notice
    aX,        \* x on A: "planned", "started", "ok"
    aY,        \* y on A: "none", "started", "ok"
    aCh,       \* the child start on A: "planned", "flying", "ok", "failed"
    relX,      \* x's intent at the relay, pushed before the force: "none", "open", "ok"
    bI,        \* A's batch items: per effect "none", "flying", "ok", "failed", "open"
    held,      \* items the relay holds
    endIn,     \* the relay holds the end mark
    complete,  \* the relay marked the batch complete
    forged,    \* an unsigned batch completed (liar only)
    lone,      \* lone reports the relay accepted (liar only)
    imported,  \* per holder
    row,       \* per holder, per effect
    cons,      \* per holder: the batch marks x consumed
    applied,   \* per holder: it applied the batch
    seen,      \* per holder: items that resolved a row
    fork,      \* per holder: items listed in claim_fork
    ok2,       \* per holder: the person's apply_here on the step on x
    perf,      \* ghost: per effect, times carried out
    allow,     \* ghost: per effect, 1 + the person's allowances
    obs,       \* ghost: effects whose outcome A observed
    pf,        \* ghost: the second force came while the batch was incomplete
    bad

vars == <<head, knows, aX, aY, aCh, relX, bI, held, endIn, complete, forged, lone,
          imported, row, cons, applied, seen, fork, ok2, perf, allow, obs, pf, bad>>

holderV == <<imported, row, cons, applied, seen, fork, ok2>>
relayV == <<held, endIn, complete, forged, lone>>

Init ==
    /\ head = "A" /\ knows = FALSE
    /\ aX = "planned" /\ aY = "none" /\ aCh = "planned" /\ relX = "none"
    /\ bI = [e \in Effects |-> "none"]
    /\ held = {} /\ endIn = FALSE /\ complete = FALSE /\ forged = FALSE /\ lone = {}
    /\ imported = [h \in Holders |-> FALSE]
    /\ row = [h \in Holders |-> [e \in Effects |-> "none"]]
    /\ cons = [h \in Holders |-> FALSE]
    /\ applied = [h \in Holders |-> FALSE]
    /\ seen = [h \in Holders |-> {}]
    /\ fork = [h \in Holders |-> {}]
    /\ ok2 = [h \in Holders |-> FALSE]
    /\ perf = [e \in Effects |-> 0]
    /\ allow = [e \in Effects |-> 1]
    /\ obs = {} /\ pf = FALSE /\ bad = {}

Built == knows
Items == {e \in Effects : bI[e] # "none"}
TrulyComplete == knows /\ endIn /\ held = Items
\* A holder acting unattended. After a second force, B is forced away before
\* it acts unattended (a limit).
Acts(h) == head = h /\ imported[h] /\ (MaxForces = 1 \/ h = "C")
\* What the holder knows of A's batch, when it is not all of it.
Partial(h) ==
    LET k == seen[h] \cup fork[h] \cup lone IN k # {} /\ k # Items

-----------------------------------------------------------------------------
\* A, before it knows of the force.

AStartX ==
    /\ ~knows /\ aX = "planned"
    /\ aX' = "started"
    /\ UNCHANGED <<head, knows, aY, aCh, relX, bI, perf, allow, obs, pf, bad>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV

\* An effect started lands: x, y, or the child start. After the notice, an
\* act in flight still lands; its item takes the outcome until the end mark.
Land(e, out) ==
    /\ \/ e = "x" /\ aX = "started" /\ out = "ok" /\ aX' = "ok" /\ UNCHANGED <<aY, aCh>>
       \/ e = "y" /\ aY = "started" /\ out = "ok" /\ aY' = "ok" /\ UNCHANGED <<aX, aCh>>
       \/ e = "ch" /\ aCh = "flying" /\ out \in {"ok", "failed"} /\ aCh' = out
          /\ UNCHANGED <<aX, aY>>
    /\ perf' = IF out = "ok" THEN [perf EXCEPT ![e] = @ + 1] ELSE perf
    /\ obs' = obs \cup {e}
    /\ bI' = IF knows /\ ~endIn /\ bI[e] = "flying" THEN [bI EXCEPT ![e] = out] ELSE bI
    /\ UNCHANGED <<head, knows, relX, allow, pf, bad>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV

\* Before the force, A pushes x's intent (with its result if known).
APushX ==
    /\ head = "A" /\ aX \in {"started", "ok"}
    /\ relX' = IF aX = "ok" THEN "ok" ELSE "open"
    /\ relX' # relX
    /\ UNCHANGED <<head, knows, aX, aY, aCh, bI, perf, allow, obs, pf, bad>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV

\* A steps on x's result: its rule plans y, and y starts.
AStepX ==
    /\ ~knows \/ Flaw = "step_after_batch"
    /\ aX = "ok" /\ aY = "none"
    /\ aY' = "started"
    /\ UNCHANGED <<head, knows, aX, aCh, relX, bI, perf, allow, obs, pf, bad>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV

\* A's step starts the child k: the start is in flight at the wrapper.
AStartCh ==
    /\ ~knows /\ aCh = "planned"
    /\ aCh' = "flying"
    /\ UNCHANGED <<head, knows, aX, aY, relX, bI, perf, allow, obs, pf, bad>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV

\* An item's value at the notice.
ItemAt(e) ==
    LET st == CASE e = "x" -> IF aX = "planned" \/ relX = "ok" THEN "none"
                              ELSE IF aX = "ok" THEN "ok" ELSE "flying"
                [] e = "y" -> CASE aY = "none" -> "none" [] aY = "ok" -> "ok"
                                [] OTHER -> "flying"
                [] OTHER -> CASE aCh = "planned" -> "none" [] aCh = "flying" -> "flying"
                              [] OTHER -> aCh
    IN CASE st = "flying" /\ Flaw = "end_at_build" -> "open"
         [] st = "flying" /\ e = "ch" /\ Flaw = "inflight_as_failed" -> "failed"
         [] OTHER -> st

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
    /\ UNCHANGED <<head, aX, aY, aCh, relX, held, endIn, complete, forged, imported, cons,
                   applied, seen, fork, ok2, perf, allow, obs, pf>>

SendItem(e) ==
    /\ knows /\ bI[e] \notin {"none", "flying"} /\ e \notin held
    /\ held' = held \cup {e}
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, endIn, complete, forged, lone,
                   perf, allow, obs, pf, bad>>
    /\ UNCHANGED holderV

\* The end mark waits for every act in flight at the notice (rule P2).
SendEnd ==
    /\ knows /\ ~endIn /\ \A e \in Effects : bI[e] # "flying"
    /\ endIn' = TRUE
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, held, complete, forged, lone,
                   perf, allow, obs, pf, bad>>
    /\ UNCHANGED holderV

\* The relay completes the batch when its items match the end mark's count.
Complete ==
    /\ endIn /\ ~complete
    /\ held = Items \/ Flaw = "no_count_check"
    /\ complete' = TRUE
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, held, endIn, forged, lone,
                   perf, allow, obs, pf, bad>>
    /\ UNCHANGED holderV

\* Under "unsigned_batch" only: another device's empty batch for claim 1.
Forge ==
    /\ Flaw = "unsigned_batch" /\ head # "A" /\ ~complete
    /\ complete' = TRUE /\ forged' = TRUE
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, held, endIn, lone,
                   perf, allow, obs, pf, bad>>
    /\ UNCHANGED holderV

-----------------------------------------------------------------------------
\* The forces and the new holders.

Force(to) ==
    /\ \/ head = "A" /\ to = "B"
       \/ head = "B" /\ to = "C" /\ imported["B"] /\ MaxForces = 2
    /\ head' = to
    /\ pf' = (pf \/ (to = "C" /\ held # {} /\ ~complete))
    /\ UNCHANGED <<knows, aX, aY, aCh, relX, bI, perf, allow, obs, bad>>
    /\ UNCHANGED relayV /\ UNCHANGED holderV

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
                  ch |-> IF Flaw = "carry_planned_stays" THEN "planned" ELSE "unknown"]]
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, cons, applied, seen, fork, ok2,
                   perf, allow, obs, pf, bad>>
    /\ UNCHANGED relayV

\* The row an item gives.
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
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, imported, ok2, perf, allow, obs, pf>>
    /\ UNCHANGED relayV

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
    /\ applied' = [applied EXCEPT ![h] = (seen'[h] \cup fork'[h]) = held]
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, imported, ok2, perf, allow, obs, pf,
                   bad>>
    /\ UNCHANGED relayV

\* The holder's rule plans y on x's result, and y is carried out (rule P1:
\* only on a complete batch that does not mark x consumed, or with the
\* person's apply_here).
StepY(h) ==
    /\ Acts(h) /\ row[h]["x"] \in OkX
    /\ row[h]["y"] = "none"
    /\ \/ ok2[h]
       \/ row[h]["x"] # "okL" /\ applied[h] /\ ~cons[h]
       \/ row[h]["x"] \in {"okI", "okP"} /\ Flaw = "step_on_import"
       \/ row[h]["x"] = "okL"
    /\ row' = [row EXCEPT ![h]["y"] = "done"]
    /\ perf' = [perf EXCEPT !["y"] = @ + 1]
    /\ bad' = IF Partial(h) THEN bad \cup {"partial"} ELSE bad
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, imported, cons, applied, seen, fork,
                   ok2, allow, obs, pf>>
    /\ UNCHANGED relayV

\* The holder starts the child k: only when no row for the name is unknown
\* (the widened refusal), or a planned start under "carry_planned_stays".
StartChild(h) ==
    /\ Acts(h)
    /\ \/ row[h]["ch"] \in {"failed", "planned"}
       \/ row[h]["ch"] = "unknown" /\ Flaw = "no_name_widening"
    /\ row' = [row EXCEPT ![h]["ch"] = "mine"]
    /\ perf' = [perf EXCEPT !["ch"] = @ + 1]
    /\ bad' = IF row[h]["ch"] = "unknown" THEN bad \cup {"name_reused"} ELSE bad
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, imported, cons, applied, seen, fork,
                   ok2, allow, obs, pf>>
    /\ UNCHANGED relayV

\* Under "carry_planned_stays" only: x imported planned is started again.
StartX(h) ==
    /\ Acts(h) /\ row[h]["x"] = "planned"
    /\ row' = [row EXCEPT ![h]["x"] = "okB"]
    /\ perf' = [perf EXCEPT !["x"] = @ + 1]
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, imported, cons, applied, seen, fork,
                   ok2, allow, obs, pf, bad>>
    /\ UNCHANGED relayV

\* The person resolves an unknown row. `it_did_not` on the child start lets
\* the holder start it again.
Person(h, e, c) ==
    /\ head = h /\ imported[h] /\ e \in {"x", "ch"} /\ row[h][e] = "unknown"
    /\ row' = [row EXCEPT ![h][e] = IF c = "happened" THEN (IF e = "x" THEN "okP" ELSE "ok")
                                    ELSE "failed"]
    /\ allow' = IF e = "ch" /\ c = "did_not" THEN [allow EXCEPT !["ch"] = @ + 1] ELSE allow
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, imported, cons, applied, seen, fork,
                   ok2, perf, obs, pf, bad>>
    /\ UNCHANGED relayV

\* The person's apply_here on the step on x's result.
ApplyHere(h) ==
    /\ head = h /\ imported[h] /\ row[h]["x"] \in OkX /\ row[h]["y"] = "none" /\ ~ok2[h]
    /\ ok2' = [ok2 EXCEPT ![h] = TRUE]
    /\ allow' = [allow EXCEPT !["y"] = @ + 1]
    /\ UNCHANGED <<head, knows, aX, aY, aCh, relX, bI, imported, row, cons, applied, seen,
                   fork, perf, obs, pf, bad>>
    /\ UNCHANGED relayV

Next ==
    \/ AStartX \/ APushX \/ AStepX \/ AStartCh \/ SendEnd \/ Complete \/ Forge
    \/ \E e \in Effects : \/ SendItem(e)
                          \/ \E o \in {"ok", "failed"} : Land(e, o)
    \/ \E r \in Routes : Notice(r)
    \/ \E h \in Holders :
         \/ Force(h) \/ Import(h) \/ ApplyBatch(h) \/ StepY(h) \/ StartChild(h)
         \/ StartX(h) \/ ApplyHere(h)
         \/ \E e \in Effects : \/ ApplyItem(h, e)
                               \/ \E c \in {"happened", "did_not"} : Person(h, e, c)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Properties

TypeOK ==
    /\ head \in {"A"} \cup Holders
    /\ held \subseteq Effects

\* (1) No step of the new holder sees part of a displaced holder's batch.
BatchAtomic == "partial" \notin bad

\* (2) The new holder does not carry out y again without the person.
DependentNoDuplicate == perf["y"] <= allow["y"]

\* (3) No item of an incomplete batch resolves a row or reaches a step.
IncompleteHeld == "incomplete" \notin bad

\* (4) An outcome A observed stays with A until it is in its batch, or is at
\* the relay; every item of a batch a holder applied resolved its row or is
\* listed in claim_fork.
ResultNotLost ==
    /\ \A e \in obs : ~knows \/ bI[e] \in {"ok", "failed", "flying"}
                      \/ (e = "x" /\ relX = "ok")
    /\ \A h \in Holders : applied[h] /\ ~forged => held \subseteq seen[h] \cup fork[h]

\* (5) A start in flight imports unknown, and the child's name is not used
\* again while a row for it is unknown: the child starts at most once plus
\* the person's it_did_not.
ChildStartBlocked == "name_reused" \notin bad /\ perf["ch"] <= allow["ch"]

\* (6) A forced-away host gets only the notice, on every route.
NoticeOnly == "served" \notin bad

\* (7) The carry model's property, here for x: no automatic duplicate.
NoAutoDuplicate == perf["x"] <= allow["x"]

\* Witnesses: each must be violated, showing the run it names is reachable.
\* A three-item batch applied at once, then the step on x's result.
WitnessBatchApplied ==
    ~(applied["B"] /\ seen["B"] = Effects /\ cons["B"])
\* A never stepped on x; its complete batch shows so, and B runs y.
WitnessDependentRuns ==
    ~(row["B"]["y"] = "done" /\ aY = "none" /\ applied["B"] /\ ~ok2["B"])
\* A's batch cut off part-way, a second force, then completed and applied
\* by C.
WitnessResentAfterForce ==
    ~(pf /\ applied["C"] /\ seen["C"] \cup fork["C"] = Effects)
\* The person resolved x before the batch came; the item is listed in
\* claim_fork.
WitnessForkListed ==
    ~("x" \in fork["B"] /\ row["B"]["x"] = "okP")
\* A start in flight at the notice lands, and the batch reports it.
WitnessChildLanded ==
    ~(knows /\ aCh = "ok" /\ row["B"]["ch"] = "ok" /\ applied["B"] /\ bI["ch"] = "ok"
      /\ "ch" \in seen["B"])
\* The wrapper refused the start; the batch says so, and B starts the child.
WitnessChildRestarted ==
    ~(aCh = "failed" /\ row["B"]["ch"] = "mine")
\* A learns of the force from a route and its batch completes.
WitnessNotice ==
    ~(knows /\ complete /\ Items # {})
\* x's result reported before the force: B asks, and runs y on apply_here.
WitnessImportedAsks ==
    ~(row["B"]["x"] = "okI" /\ ok2["B"] /\ row["B"]["y"] = "done")
=============================================================================
