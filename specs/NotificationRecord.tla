--------------------------- MODULE NotificationRecord ---------------------------
(*
 * The key and answer rules of notification records, as `vapor-notify`'s state
 * machine and `vapor-store`'s `notifications` table keep them.
 *
 * Writers (the person, and sessions) open or update records by key, each write
 * carrying a request id; surfaces answer, acknowledge, and resolve them in any
 * order and any number of times. A key sits under its writer, so two writers with
 * the same key have two records, and a request id belongs to the first writer that
 * sent it: a repeat by that writer changes nothing, and another writer's use of it
 * is refused. The model checks that a writer's key names at most one unresolved
 * record, that a request id only ever names its own writer's record, that a record
 * takes at most one answer and keeps it, and that an answer that names a version
 * applies only to that version. Clearing a resolved record's text after the
 * retention period is not modelled: it changes no field here.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    Writers,        \* Finite set of writers (e.g., {"user", "s1"})
    Keys,           \* Finite set of record keys (e.g., {"k1", "k2"})
    RequestIds,     \* Finite set of request ids (e.g., {"r1", "r2"})
    Surfaces,       \* Finite set of places an answer comes from (e.g., {"mac", "tui"})
    Values,         \* Finite set of answer values (e.g., {"a", "b"})
    MaxRecords,     \* Upper bound on records opened, for finite checking
    MaxVersion      \* Upper bound on a record's content version, for finite checking

NoAnswer == [surface |-> "none", value |-> "none", version |-> 0]
States == {"open", "acknowledged", "resolved"}
Reasons == {"none", "answered", "cleared", "expired", "withdrawn", "superseded"}

VARIABLES
    records,        \* [1..MaxRecords -> record], the first `opened` of them in use
    opened,         \* How many records were opened
    applied,        \* [1..MaxRecords -> Nat], answers applied to each record
    requests        \* [RequestIds -> [writer, record]], who sent each id, and its record

vars == <<records, opened, applied, requests>>

Ids == 1..MaxRecords
Used == 1..opened

Blank == [writer |-> "none", key |-> "none", state |-> "resolved", reason |-> "none",
          version |-> 0, answer |-> NoAnswer]
Unsent == [writer |-> "none", record |-> 0]

Unresolved(i) == records[i].state # "resolved"

TypeOK ==
    /\ opened \in 0..MaxRecords
    /\ \A i \in Ids :
        /\ records[i].state \in States
        /\ records[i].reason \in Reasons
        /\ records[i].version \in 0..MaxVersion
        /\ applied[i] \in Nat
    /\ \A r \in RequestIds :
        /\ requests[r].writer \in Writers \cup {"none"}
        /\ requests[r].record \in 0..MaxRecords

Init ==
    /\ records = [i \in Ids |-> Blank]
    /\ opened = 0
    /\ applied = [i \in Ids |-> 0]
    /\ requests = [r \in RequestIds |-> Unsent]

(* Writer `w` reports a need under key `k` with request id `r`. An id already
   sent changes nothing: the store answers its writer's repeat with what it
   answered before and refuses another writer's, so neither is a step. Otherwise the
   report updates the unresolved record of `w`'s key `k`, or opens one. *)
Report(w, k, r) ==
    /\ requests[r].writer \in {"none"}
    /\ IF \E i \in Used : records[i].writer = w /\ records[i].key = k /\ Unresolved(i)
       THEN \E i \in Used :
               /\ records[i].writer = w /\ records[i].key = k /\ Unresolved(i)
               /\ records[i].version < MaxVersion
               /\ records' = [records EXCEPT ![i].version = @ + 1]
               /\ requests' = [requests EXCEPT ![r] = [writer |-> w, record |-> i]]
               /\ UNCHANGED <<opened, applied>>
       ELSE /\ opened < MaxRecords
            /\ opened' = opened + 1
            /\ records' = [records EXCEPT ![opened + 1] =
                   [writer |-> w, key |-> k, state |-> "open", reason |-> "none",
                    version |-> 1, answer |-> NoAnswer]]
            /\ requests' = [requests EXCEPT ![r] = [writer |-> w, record |-> opened + 1]]
            /\ UNCHANGED applied

(* A surface answers what it saw at version `seen`, or at no version (0). The
   store applies it only to an unresolved record whose version it names. *)
Answer(i, s, v, seen) ==
    /\ i \in Used
    /\ IF Unresolved(i) /\ (seen = 0 \/ seen = records[i].version)
       THEN /\ records' = [records EXCEPT
                ![i].state = "resolved", ![i].reason = "answered",
                ![i].answer = [surface |-> s, value |-> v,
                               version |-> records[i].version]]
            /\ applied' = [applied EXCEPT ![i] = @ + 1]
       ELSE UNCHANGED <<records, applied>>
    /\ UNCHANGED <<opened, requests>>

Acknowledge(i) ==
    /\ i \in Used
    /\ records[i].state = "open"
    /\ records' = [records EXCEPT ![i].state = "acknowledged"]
    /\ UNCHANGED <<opened, applied, requests>>

(* The terminal shows the need was met, the request expired, the asker took it
   back, or a newer request replaced it. A resolved record does not change. *)
Resolve(i, r) ==
    /\ i \in Used
    /\ Unresolved(i)
    /\ records' = [records EXCEPT ![i].state = "resolved", ![i].reason = r]
    /\ UNCHANGED <<opened, applied, requests>>

Next ==
    \/ \E w \in Writers, k \in Keys, r \in RequestIds : Report(w, k, r)
    \/ \E i \in Ids, s \in Surfaces, v \in Values, seen \in 0..MaxVersion :
        Answer(i, s, v, seen)
    \/ \E i \in Ids : Acknowledge(i)
    \/ \E i \in Ids, r \in {"cleared", "expired", "withdrawn", "superseded"} :
        Resolve(i, r)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
(* Properties *)

\* A writer's key names at most one unresolved record.
OneOpenPerKey ==
    \A i, j \in Used :
        (i # j /\ records[i].writer = records[j].writer /\ records[i].key = records[j].key)
            => ~(Unresolved(i) /\ Unresolved(j))

\* A request id names only a record of the writer that sent it.
RequestIdIsOneWriters ==
    \A r \in RequestIds :
        requests[r].record # 0 => records[requests[r].record].writer = requests[r].writer

\* A record takes at most one answer, and an answered record is resolved as such.
FirstAnswerWins ==
    \A i \in Used :
        /\ applied[i] <= 1
        /\ (applied[i] = 1) <=> (records[i].reason = "answered")
        /\ (applied[i] = 1) => records[i].state = "resolved"

\* An applied answer is to the version the record had when it applied.
AnswerToSeenVersion ==
    \A i \in Used :
        applied[i] = 1 => records[i].answer.version = records[i].version

\* Once resolved, a record's lifecycle never changes again: a later answer cannot
\* replace the first. (Retention later clears its text, which is not modelled.)
ResolvedIsFinal ==
    [][\A i \in Ids :
        records[i].state = "resolved" /\ i <= opened
            => records'[i] = records[i]]_vars

=============================================================================
