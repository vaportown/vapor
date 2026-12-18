--------------------------- MODULE MissionActorStep ---------------------------
(*
 * The step and journal of the mission actor.
 *
 * A mission has a mailbox (a durable log of events) and a journal. A step takes
 * the next event and commits, in one transaction, the mission's new state, the
 * mailbox cursor, and one row per effect the step asked for, each `planned`
 * under a stable key. The daemon carries out an effect in three durable moves:
 * it writes the row `started`, hands the request to the target, and records the
 * result (`ok` or `failed`) in one transaction with a result event in the
 * mailbox. A target queues a request, claims it, and then carries it out or
 * refuses it, and it does so whether or not the daemon is running.
 *
 * The daemon can crash between any two moves. At restart it loads the state
 * from durable storage and observes every row still `started`: a request the
 * target carried out or refused gives that exact result when available.
 * A lost acknowledgement can leave an applied effect unknown. A request still queued
 * is cancelled at the target (a conditional fence) and gives `failed`; a request
 * already claimed gives `unknown`. An `unknown` result opens an outcome Decision
 * (`it_happened`, `it_did_not`, `retry`, `leave_unknown`); a later exact
 * observation of what the target did resolves it, and no observation writes
 * `failed` for a request the target may still carry out. `retry` is the
 * person's act: it records `it_did_not` and carries out the same command again
 * under a new key. A result is accepted only for a row that is `started`. The
 * model's mission retries a failed effect once, as a new effect with a new
 * key, which is the kind of rule a mission may hold.
 *
 * The mission's state is the sequence of events it has handled, so the state
 * the journal implies is the journal itself. Each external event asks for one
 * effect per slot; an operation is an (event, slot) pair, and its retries are
 * generations of it.
 *
 * `Flaw` selects a liar configuration that breaks one rule on purpose:
 *   "none"           the design as modelled
 *   "split_step"     the effect rows are written after the state, separately
 *   "stale_snapshot" the state snapshot is written after the journal, separately
 *   "cursor_late"    the mailbox cursor is written after the step, separately
 *   "no_mark"        an effect is handed to its target before its row is started
 *   "probe"          restart writes `failed` for a request the target has not
 *                    finished, without cancelling it first
 *   "rule_did_not"   a rule, not the person, answers an outcome Decision with
 *                    `it_did_not`, and the mission retries
 *   "fence_no_cancel" restart writes `failed` for a queued request but does not
 *                    cancel it at the target
 *   "retry_on_unknown" a step that takes an `unknown` result retries at once
 *   "answer_keeps_open" an answer resolves the effect and leaves its Decision
 *                    open
 *   "rule_retries"   a rule, not the person, answers an outcome Decision with
 *                    `retry`
 *   "observe_fails_claimed" a later observation resolves an unknown row as
 *                    `failed` while its target may still carry out the request
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    Ext,         \* External events that arrive in the mailbox, e.g. {"e1"}
    Slots,       \* Effects per step, e.g. {1, 2}
    MaxRetry,    \* Retries of one operation (new keys), e.g. 1
    MaxCrash,    \* Bound on daemon crashes
    Flaw         \* "none" or one liar, as listed above

Ops == Ext \X Slots
Gens == 0..MaxRetry
Keys == Ops \X Gens
Op(k) == k[1]
Gen(k) == k[2]
Statuses == {"none", "planned", "started", "ok", "failed", "unknown"}
Writers == {"", "exec", "fence", "observe", "unavailable", "rule", "person"}
Outs == {"ok", "failed", "unknown"}
\* A result event; "retry" is the person's `retry` answer.
EventOuts == Outs \cup {"retry"}
ExtEvents == [src : {"ext"}, id : Ext]
ResultEvents == [src : {"res"}, key : Keys, out : EventOuts]

\* The effects a step asks for. An external event asks for one per slot. A
\* failed result, or the person's retry, asks for the next generation of the
\* same operation.
Eff(ev) ==
    IF ev.src = "ext" THEN {<<<<ev.id, s>>, 0>> : s \in Slots}
    ELSE IF (ev.out \in {"failed", "retry"}
             \/ (Flaw = "retry_on_unknown" /\ ev.out = "unknown"))
            /\ Gen(ev.key) < MaxRetry
         THEN {<<Op(ev.key), Gen(ev.key) + 1>>}
         ELSE {}

VARIABLES
    log,       \* durable mailbox: sequence of events
    arrived,   \* external events already appended (each arrives once)
    journal,   \* durable: the events the mission has handled, in order
    cursor,    \* durable: how many mailbox events are handled
    snap,      \* durable: the mission state snapshot
    status,    \* durable: [Keys -> Statuses]
    by,        \* durable: [Keys -> Writers], who wrote the result
    asked,     \* durable: keys with an open outcome Decision
    queued,    \* the world: requests at a target, not yet claimed, <<k, life>>
    claimed,   \* the world: requests a target claimed and has not finished
    landed,    \* the world: [Keys -> {"no", "ok", "failed"}]
    done,      \* the world: [Ops -> Nat], times an operation was carried out
    up,        \* the daemon is running
    life,      \* incarnation of the daemon (crash count)
    mem,       \* volatile: the mission state in memory
    lag,       \* volatile: the part of a split step not yet written ("" when none)
    sent,      \* volatile: keys handed to a target in this life
    replies    \* volatile: results received in this life, <<k, out>>

vars == <<log, arrived, journal, cursor, snap, status, by, asked, queued, claimed,
          landed, done, up, life, mem, lag, sent, replies>>
world == <<queued, claimed, landed, done>>

Init ==
    /\ log = <<>> /\ arrived = {} /\ journal = <<>> /\ cursor = 0 /\ snap = <<>>
    /\ status = [k \in Keys |-> "none"]
    /\ by = [k \in Keys |-> ""]
    /\ asked = {}
    /\ queued = {} /\ claimed = {}
    /\ landed = [k \in Keys |-> "no"]
    /\ done = [o \in Ops |-> 0]
    /\ up = TRUE /\ life = 0 /\ mem = <<>> /\ lag = "" /\ sent = {} /\ replies = {}

Idle == up /\ lag = ""
OnWire(k) == \E l \in 0..MaxCrash : <<k, l>> \in queued \cup claimed
Planned(ev) == [k \in Keys |-> IF k \in Eff(ev) THEN "planned" ELSE status[k]]

Arrive(e) ==
    /\ e \notin arrived
    /\ arrived' = arrived \cup {e}
    /\ log' = Append(log, [src |-> "ext", id |-> e])
    /\ UNCHANGED <<journal, cursor, snap, status, by, asked, world, up, life, mem,
                   lag, sent, replies>>

\* One step: the next event, the new state, the cursor, and the effect rows.
\* Under a flaw, one part is left for a second write (`lag`).
Step ==
    /\ Idle
    /\ cursor < Len(log)
    /\ LET ev == log[cursor + 1]
           newState == Append(journal, ev)
           lagPart == CASE Flaw = "split_step"     -> "rows"
                        [] Flaw = "stale_snapshot" -> "snap"
                        [] Flaw = "cursor_late"    -> "cursor"
                        [] OTHER                   -> ""
       IN /\ journal' = newState
          /\ mem' = newState
          /\ snap' = IF lagPart = "snap" THEN snap ELSE newState
          /\ cursor' = IF lagPart = "cursor" THEN cursor ELSE cursor + 1
          /\ status' = IF lagPart = "rows" THEN status ELSE Planned(ev)
          /\ lag' = lagPart
    /\ UNCHANGED <<log, arrived, by, asked, world, up, life, sent, replies>>

\* The second write of a split step (liar configurations only).
FinishLag ==
    /\ up /\ lag # ""
    /\ snap' = IF lag = "snap" THEN journal ELSE snap
    /\ cursor' = IF lag = "cursor" THEN cursor + 1 ELSE cursor
    /\ status' = IF lag = "rows" THEN Planned(journal[Len(journal)]) ELSE status
    /\ lag' = ""
    /\ UNCHANGED <<log, arrived, journal, by, asked, world, up, life, mem, sent,
                   replies>>

\* Write the row `started`, then hand the request to its target.
Start(k) ==
    /\ Idle
    /\ status[k] = "planned"
    /\ k \notin sent
    /\ status' = IF Flaw = "no_mark" THEN status ELSE [status EXCEPT ![k] = "started"]
    /\ queued' = queued \cup {<<k, life>>}
    /\ sent' = sent \cup {k}
    /\ UNCHANGED <<log, arrived, journal, cursor, snap, by, asked, claimed, landed,
                   done, up, life, mem, lag, replies>>

\* The target claims a queued request (the daemon may be down).
Claim(r) ==
    /\ r \in queued
    /\ queued' = queued \ {r}
    /\ claimed' = claimed \cup {r}
    /\ UNCHANGED <<log, arrived, journal, cursor, snap, status, by, asked, landed,
                   done, up, life, mem, lag, sent, replies>>

\* The target carries out or refuses a claimed request. The reply reaches the
\* daemon only in the life that sent it.
Perform(r, out) ==
    /\ r \in claimed
    /\ claimed' = claimed \ {r}
    /\ landed' = [landed EXCEPT ![r[1]] = out]
    /\ done' = IF out = "ok" THEN [done EXCEPT ![Op(r[1])] = @ + 1] ELSE done
    /\ replies' = IF up /\ r[2] = life THEN replies \cup {<<r[1], out>>} ELSE replies
    /\ UNCHANGED <<log, arrived, journal, cursor, snap, status, by, asked, queued,
                   up, life, mem, lag, sent>>

\* The result row and its result event, in one transaction. A retry records
\* `failed` and its event asks for the new key.
WriteResult(k, out, who) ==
    /\ status' = [status EXCEPT ![k] = IF out = "retry" THEN "failed" ELSE out]
    /\ by' = [by EXCEPT ![k] = who]
    /\ log' = Append(log, [src |-> "res", key |-> k, out |-> out])
    /\ asked' = IF out = "unknown" THEN asked \cup {k}
              ELSE IF Flaw = "answer_keeps_open" THEN asked ELSE asked \ {k}

Record(k, out) ==
    /\ Idle
    /\ <<k, out>> \in replies
    /\ replies' = replies \ {<<k, out>>}
    /\ IF status[k] = "started"
       THEN WriteResult(k, out, "exec")
       ELSE UNCHANGED <<status, by, log, asked>>
    /\ UNCHANGED <<arrived, journal, cursor, snap, world, up, life, mem, lag, sent>>

Crash ==
    /\ up /\ life < MaxCrash
    /\ up' = FALSE /\ life' = life + 1
    /\ mem' = <<>> /\ lag' = "" /\ sent' = {} /\ replies' = {}
    /\ UNCHANGED <<log, arrived, journal, cursor, snap, status, by, asked, world>>

\* Restart loads the state from the durable snapshot.
Restart ==
    /\ ~up
    /\ up' = TRUE /\ mem' = snap
    /\ UNCHANGED <<log, arrived, journal, cursor, snap, status, by, asked, world,
                   life, lag, sent, replies>>

\* At restart, observe a row left `started` by an earlier life.
Observe(k) ==
    /\ Idle
    /\ status[k] = "started"
    /\ k \notin sent
    /\ IF landed[k] # "no"
       THEN /\ \/ WriteResult(k, landed[k], "observe")
               \/ /\ landed[k] = "ok"
                  /\ WriteResult(k, "unknown", "unavailable")
            /\ UNCHANGED <<queued, claimed>>
       ELSE IF Flaw = "probe"
       THEN /\ WriteResult(k, "failed", "observe")
            /\ UNCHANGED <<queued, claimed>>
       ELSE IF \E l \in 0..MaxCrash : <<k, l>> \in queued
       THEN /\ WriteResult(k, "failed", "fence")
            /\ queued' = IF Flaw = "fence_no_cancel" THEN queued
                         ELSE {r \in queued : r[1] # k}
            /\ UNCHANGED claimed
       ELSE /\ WriteResult(k, "unknown", "observe")
            /\ UNCHANGED <<queued, claimed>>
    /\ UNCHANGED <<arrived, journal, cursor, snap, landed, done, up, life, mem, lag,
                   sent, replies>>

\* A later observation of an unknown row: an exact result the target gave
\* resolves it. It never writes `failed` for a request still at the target.
ResolveUnknown(k) ==
    /\ Idle
    /\ status[k] = "unknown"
    /\ IF landed[k] # "no"
       THEN WriteResult(k, landed[k], "observe")
       ELSE /\ Flaw = "observe_fails_claimed" /\ OnWire(k)
            /\ WriteResult(k, "failed", "observe")
    /\ UNCHANGED <<arrived, journal, cursor, snap, world, up, life, mem, lag, sent,
                   replies>>

\* A handler stage answers an outcome Decision. Only the person may say
\* `it_did_not`, or `retry`, about a request a target may still carry out.
Answer(k, stage, choice) ==
    /\ Idle
    /\ k \in asked
    /\ status[k] = "unknown"
    /\ (choice = "it_did_not" /\ stage = "rule") => Flaw = "rule_did_not"
    /\ (choice = "retry" /\ stage = "rule") => Flaw = "rule_retries"
    /\ CASE choice = "it_happened"   -> WriteResult(k, "ok", stage)
         [] choice = "it_did_not"    -> WriteResult(k, "failed", stage)
         [] choice = "retry"         -> WriteResult(k, "retry", stage)
         [] choice = "leave_unknown" -> /\ asked' = asked \ {k}
                                        /\ UNCHANGED <<status, by, log>>
    /\ UNCHANGED <<arrived, journal, cursor, snap, world, up, life, mem, lag, sent,
                   replies>>

Next ==
    \/ \E e \in Ext : Arrive(e)
    \/ Step
    \/ FinishLag
    \/ \E k \in Keys : Start(k) \/ Observe(k) \/ ResolveUnknown(k)
    \/ \E k \in Keys, s \in {"rule", "person"},
          c \in {"it_happened", "it_did_not", "retry", "leave_unknown"} : Answer(k, s, c)
    \/ \E r \in queued : Claim(r)
    \/ \E r \in claimed, out \in {"ok", "failed"} : Perform(r, out)
    \/ \E r \in replies : Record(r[1], r[2])
    \/ Crash
    \/ Restart

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ cursor \in 0..Len(log)
    /\ status \in [Keys -> Statuses]
    /\ by \in [Keys -> Writers]
    /\ landed \in [Keys -> {"no", "ok", "failed"}]
    /\ up \in BOOLEAN
    /\ lag \in {"", "rows", "snap", "cursor"}
    /\ \A i \in 1..Len(log) : log[i] \in ExtEvents \cup ResultEvents

\* No operation is carried out twice, across crashes and retries, unless the
\* person answered an outcome Decision with `it_did_not` and was wrong.
OperationOnce ==
    \A o \in Ops :
        done[o] <= 1 \/ \E g \in Gens : by[<<o, g>>] = "person"

\* Nothing reaches a target before its row is durably `started`.
IntentBeforeEffect ==
    \A k \in Keys :
        (OnWire(k) \/ landed[k] # "no") => status[k] \notin {"none", "planned"}

\* A `failed` result the daemon wrote is true: the request can no longer be
\* carried out, and was not.
FailedIsFinal ==
    \A k \in Keys :
        (status[k] = "failed" /\ by[k] # "person") => (~OnWire(k) /\ landed[k] # "ok")

\* spec[verify journal.unknown-no-repeat]
\* A retry (a later generation) follows only a known failure or the person's
\* answer: an unknown never turns into a retry by itself.
RetryOnlyAfterKnownFailure ==
    \A k \in Keys :
        (Gen(k) > 0 /\ status[k] # "none") =>
            LET prev == <<Op(k), Gen(k) - 1>>
            IN status[prev] = "failed" /\ by[prev] \in {"exec", "fence", "observe", "person"}

\* Witness a restart that cannot see an effect the receiver already applied.
AppliedAlwaysObserved ==
    \A k \in Keys : by[k] # "unavailable" \/ status[k] # "unknown" \/ landed[k] # "ok"

\* Every mailbox event up to the cursor is handled exactly once, in order, and
\* nothing beyond the cursor is handled.
EventsHandledOnce ==
    lag = "" => /\ Len(journal) = cursor
                /\ \A i \in 1..cursor : journal[i] = log[i]

\* The durable snapshot, and the state in memory after a restart, equal the
\* state the journal implies.
StateIsJournal ==
    lag = "" => /\ snap = journal
                /\ up => mem = journal

\* A step's effect rows exist exactly when its state change exists.
StepAllOrNothing ==
    lag = "" =>
        \A k \in Keys :
            (status[k] # "none") <=> (\E i \in 1..Len(journal) : k \in Eff(journal[i]))

\* An outcome Decision is open only while its effect is unknown.
DecisionOnlyForUnknown ==
    \A k \in asked : status[k] = "unknown"
=============================================================================
