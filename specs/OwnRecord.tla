------------------------------ MODULE OwnRecord ------------------------------
(*
 * A host's own prompt, working folder, and terminal session name, while the
 * legacy session record stops carrying them to the relay.
 *
 * One field stands for all three. The host H holds its own value "p" at stamp
 * 1. A new build sends the field blank and re-stamps it once, keeping "p"
 * locally, and refuses any blank or changed value of its own fields from the
 * relay. A released host sends its whole record with each field's own stamp
 * on every state change, and takes a remote field only when its stamp is
 * strictly later. The relay merges a field by stamp and, on equal stamps,
 * takes the incoming value when it is at least as large ("p" is larger than
 * the blank ""). The relay's scrub blanks its stored copy keeping the stamp
 * and writing no changelog entry; with `ScrubFix` it also remembers the stamp
 * it blanked and refuses a non-blank value at or below it.
 *
 * `RelayHonest = FALSE` lets the relay serve any value at any stamp. The
 * legacy record is plaintext, so that is what a relay that lies can do.
 *)
EXTENDS Integers

CONSTANTS Build, RelayHonest, ScrubFix, MaxStamp

VARIABLES
    local,      \* H's own copy [v, h]
    stored,     \* The relay's stored copy [v, h]
    log,        \* Changelog entries the relay serves: set of [v, h]
    scrubbed,   \* The scrub has run (stamp it blanked, 0 if not)
    restamped   \* A new build has re-stamped its own field
vars == <<local, stored, log, scrubbed, restamped>>

Vals == {"p", ""}
Larger(a, b) == a = "p" /\ b = ""   \* canonical order of the two values

Init ==
    /\ local = [v |-> "p", h |-> 1]
    /\ stored = [v |-> "p", h |-> 1]
    /\ log = {[v |-> "p", h |-> 1]}
    /\ scrubbed = 0
    /\ restamped = FALSE

\* The relay's merge of one pushed field.
RelayTakes(c) ==
    /\ ~(ScrubFix /\ scrubbed # 0 /\ c.v # "" /\ c.h <= scrubbed)
    /\ \/ c.h > stored.h
       \/ (c.h = stored.h /\ (c.v = stored.v \/ Larger(c.v, stored.v)))

Push(c) ==
    IF RelayTakes(c) /\ c # stored
    THEN /\ stored' = c /\ log' = log \cup {c}
    ELSE UNCHANGED <<stored, log>>

\* A released host changes its record's state and sends the whole record,
\* this field with its own unchanged stamp.
ReleasedWrite ==
    /\ Build = "released"
    /\ Push(local)
    /\ UNCHANGED <<local, scrubbed, restamped>>

\* A new build re-stamps its own field blank once and keeps its own value.
Restamp ==
    /\ Build = "new" /\ ~restamped /\ local.h < MaxStamp
    /\ restamped' = TRUE
    /\ Push([v |-> "", h |-> local.h + 1])
    /\ UNCHANGED <<local, scrubbed>>

Scrub ==
    /\ scrubbed = 0
    /\ scrubbed' = stored.h
    /\ stored' = [v |-> "", h |-> stored.h]
    /\ UNCHANGED <<local, log, restamped>>

\* H applies what the relay serves: a changelog entry, its stored copy when
\* H catches up, or with a lying relay anything at all.
Apply(c) ==
    /\ local' =
         IF Build = "new" THEN local   \* own fields are never taken from the relay
         ELSE IF c.h > local.h THEN c ELSE local
    /\ UNCHANGED <<stored, log, scrubbed, restamped>>

Serve ==
    \/ \E c \in log : Apply(c)
    \/ Apply(stored)
    \/ (~RelayHonest /\ \E v \in Vals, h \in 1..MaxStamp : Apply([v |-> v, h |-> h]))

Next == ReleasedWrite \/ Restamp \/ Scrub \/ Serve

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* The host's own value is never overwritten by anything from the relay.
OwnRecordKept == local.v = "p"

\* Once the relay has blanked its copy, it stays blank.
ScrubHolds == scrubbed # 0 => stored.v = ""
=============================================================================
