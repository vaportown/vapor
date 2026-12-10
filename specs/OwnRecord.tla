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
 * The record also names its host (`hid`), and in the legacy shape that
 * field is a plaintext claim the relay can rewrite. `Recog` says how a new
 * build recognises its own records: "store", by the session being in its own
 * store (the rule), or "host_id", by the incoming record's `hid` (a mutant).
 *
 * `RelayHonest = FALSE` lets the relay serve any value, stamp, and host at
 * all, which the plaintext legacy shape permits. A released host follows the
 * legacy merge rule (a strictly later stamp wins), so for it the property is
 * stated with a relay that follows its own merge rule.
 *)
EXTENDS Integers

CONSTANTS Build, RelayHonest, ScrubFix, Recog, MaxStamp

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
    /\ local = [v |-> "p", h |-> 1, hid |-> "H"]
    /\ stored = [v |-> "p", h |-> 1, hid |-> "H"]
    /\ log = {[v |-> "p", h |-> 1, hid |-> "H"]}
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
    /\ Push([v |-> "", h |-> local.h + 1, hid |-> "H"])
    /\ UNCHANGED <<local, scrubbed>>

Scrub ==
    /\ scrubbed = 0
    /\ scrubbed' = stored.h
    /\ stored' = [stored EXCEPT !.v = ""]
    /\ UNCHANGED <<local, log, restamped>>

\* H applies what the relay serves: a changelog entry, its stored copy when
\* H catches up, or with a lying relay anything at all.
Apply(c) ==
    /\ local' =
         IF Build = "new"
         THEN \* Its own fields are never taken from the relay. The mutant
              \* takes a record that claims another host as that host's.
              IF Recog = "store" \/ c.hid = "H" THEN local ELSE c
         ELSE IF c.h > local.h THEN c ELSE local
    /\ UNCHANGED <<stored, log, scrubbed, restamped>>

Serve ==
    \/ \E c \in log : Apply(c)
    \/ Apply(stored)
    \/ (~RelayHonest /\ \E v \in Vals, h \in 1..MaxStamp, hid \in {"H", "O"} :
           Apply([v |-> v, h |-> h, hid |-> hid]))

Next == ReleasedWrite \/ Restamp \/ Scrub \/ Serve

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* The host's own value is never overwritten by anything from the relay.
\* Under the store rule this holds because the rule takes nothing for an own
\* record: the check is that the mechanism is present, and the host_id
\* mutant shows what it prevents.
OwnRecordKept == local.v = "p" /\ local.hid = "H"

\* A record whose host is this host never takes the prompt, folder, or
\* session name from the relay (the same check, by the name the design uses).
OwnRecordHostId == OwnRecordKept

\* Once the relay has blanked its copy, it stays blank.
ScrubHolds == scrubbed # 0 => stored.v = ""
=============================================================================
