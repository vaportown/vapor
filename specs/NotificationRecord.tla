--------------------------- MODULE NotificationRecord ---------------------------
(*
 * The key and answer rules of notification records, as `vapor-notify`'s state
 * machine and `vapor-store`'s `notifications` table keep them.
 *
 * Reports open or update records by key; surfaces answer, acknowledge, and resolve
 * them in any order and any number of times. The model checks that a key names at
 * most one unresolved record, that a record takes at most one answer and keeps it,
 * and that an answer that names a version applies only to that version.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    Keys,           \* Finite set of record keys (e.g., {"k1", "k2"})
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
    applied         \* [1..MaxRecords -> Nat], answers applied to each record

vars == <<records, opened, applied>>

Ids == 1..MaxRecords
Used == 1..opened

Blank == [key |-> "none", state |-> "resolved", reason |-> "none",
          version |-> 0, answer |-> NoAnswer]

Unresolved(i) == records[i].state # "resolved"

TypeOK ==
    /\ opened \in 0..MaxRecords
    /\ \A i \in Ids :
        /\ records[i].state \in States
        /\ records[i].reason \in Reasons
        /\ records[i].version \in 0..MaxVersion
        /\ applied[i] \in Nat

Init ==
    /\ records = [i \in Ids |-> Blank]
    /\ opened = 0
    /\ applied = [i \in Ids |-> 0]

(* A need is reported: it updates the unresolved record of its key, or opens one. *)
Report(k) ==
    IF \E i \in Used : records[i].key = k /\ Unresolved(i)
    THEN \E i \in Used :
            /\ records[i].key = k /\ Unresolved(i)
            /\ records[i].version < MaxVersion
            /\ records' = [records EXCEPT ![i].version = @ + 1]
            /\ UNCHANGED <<opened, applied>>
    ELSE /\ opened < MaxRecords
         /\ opened' = opened + 1
         /\ records' = [records EXCEPT ![opened + 1] =
                [key |-> k, state |-> "open", reason |-> "none",
                 version |-> 1, answer |-> NoAnswer]]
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
    /\ UNCHANGED opened

Acknowledge(i) ==
    /\ i \in Used
    /\ records[i].state = "open"
    /\ records' = [records EXCEPT ![i].state = "acknowledged"]
    /\ UNCHANGED <<opened, applied>>

(* The terminal shows the need was met, the request expired, the asker took it
   back, or a newer request replaced it. A resolved record does not change. *)
Resolve(i, r) ==
    /\ i \in Used
    /\ Unresolved(i)
    /\ records' = [records EXCEPT ![i].state = "resolved", ![i].reason = r]
    /\ UNCHANGED <<opened, applied>>

Next ==
    \/ \E k \in Keys : Report(k)
    \/ \E i \in Ids, s \in Surfaces, v \in Values, seen \in 0..MaxVersion :
        Answer(i, s, v, seen)
    \/ \E i \in Ids : Acknowledge(i)
    \/ \E i \in Ids, r \in {"cleared", "expired", "withdrawn", "superseded"} :
        Resolve(i, r)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
(* Properties *)

\* A key names at most one unresolved record.
OneOpenPerKey ==
    \A i, j \in Used :
        (i # j /\ records[i].key = records[j].key)
            => ~(Unresolved(i) /\ Unresolved(j))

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

\* Once resolved, a record never changes again: a later answer cannot replace the first.
ResolvedIsFinal ==
    [][\A i \in Ids :
        records[i].state = "resolved" /\ i <= opened
            => records'[i] = records[i]]_vars

=============================================================================
