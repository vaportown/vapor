---------------------------- MODULE Telemetry ----------------------------
\* Copyright 2026 XTE Industries LLC
\* SPDX-License-Identifier: FSL-1.1-MIT
\* A token stands for an immutable event with a fresh UUID. The lock serializes
\* local actions. Begin is the decision to send. A wire request can outlive
\* revocation. A lost reply can duplicate delivery of the same token.
EXTENDS Naturals, Sequences, FiniteSets
CONSTANT Fault
VARIABLES mode, next, pending, queue, wire, bad
vars == <<mode, next, pending, queue, wire, bad>>
Init == /\ mode = "notice" /\ next = 1 /\ pending = {} /\ queue = <<>>
        /\ wire = <<>> /\ bad = FALSE
Enable == /\ mode # "on" /\ mode' = "on"
          /\ UNCHANGED <<next, pending, queue, wire, bad>>
Record == /\ mode = "on" /\ next <= 4
          /\ queue' = Append(queue, next) /\ pending' = pending \cup {next}
          /\ next' = next + 1 /\ UNCHANGED <<mode, wire, bad>>
\* A reset invalidates the old generation even if the program stays on.
Revoke == /\ mode = "on" /\ mode' \in {"off", "on"}
          /\ pending' = {} /\ queue' = IF Fault = "reuse" THEN queue ELSE <<>>
          /\ UNCHANGED <<next, wire, bad>>
Prefix(n) == SubSeq(queue, 1, n)
Suffix(n) == SubSeq(queue, n+1, Len(queue))
Tokens(s) == {s[i] : i \in 1..Len(s)}
Begin == /\ mode = "on" /\ Len(wire) = 0
         /\ \E n \in 1..Len(queue) :
            /\ wire' = Prefix(n)
            /\ bad' = (bad \/ ~(Tokens(Prefix(n)) \subseteq pending))
            /\ queue' = IF Fault = "take" THEN Suffix(n) ELSE queue
         /\ UNCHANGED <<mode, next, pending>>
LoseReply == /\ Len(wire) > 0 /\ wire' = <<>>
             /\ UNCHANGED <<mode, next, pending, queue, bad>>
Ack == /\ Len(wire) > 0 /\ wire' = <<>>
       /\ pending' = pending \ Tokens(wire)
       /\ queue' = IF Len(wire) <= Len(queue) /\
                      (Fault = "late" \/ Prefix(Len(wire)) = wire)
                   THEN Suffix(Len(wire)) ELSE queue
       /\ UNCHANGED <<next, mode, bad>>
Next == Enable \/ Record \/ Revoke \/ Begin \/ LoseReply \/ Ack
Spec == Init /\ [][Next]_vars
OnlyCurrent == ~bad
NoLoss == pending \subseteq (Tokens(queue) \cup Tokens(wire))
=============================================================================
