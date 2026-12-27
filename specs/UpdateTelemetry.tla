------------------------- MODULE UpdateTelemetry --------------------------
\* Copyright 2026 XTE Industries LLC
\* SPDX-License-Identifier: FSL-1.1-MIT
\* At most two installer switches and one consent reset. Each switch picks
\* its own release folder. Version equality is independent of folder equality
\* because a rebuild can report the same version. A generation stands for an
\* install ID. Local receipt actions serialize on the consent lock.
EXTENDS Naturals
CONSTANT Fault
VARIABLES generation, opened, current, pending, owner, expired,
          finished, duplicate, stale, leaked
vars == <<generation, opened, current, pending, owner, expired,
          finished, duplicate, stale, leaked>>
Init == /\ generation = 1 /\ opened = 0 /\ current = 0 /\ pending = 0
        /\ owner = 0 /\ expired = FALSE /\ finished = {}
        /\ duplicate = FALSE /\ stale = FALSE /\ leaked = FALSE

Begin == /\ current < 2 /\ opened = 0 /\ opened' = generation
         /\ UNCHANGED <<generation, current, pending, owner, expired,
                        finished, duplicate, stale, leaked>>
\* Decline, verification failure, or an interruption before activation.
Cancel == /\ opened # 0 /\ opened' = 0
          /\ UNCHANGED <<generation, current, pending, owner, expired,
                         finished, duplicate, stale, leaked>>
\* Even if deleting the old receipt fails, a reset must stop its events.
Reset == /\ generation = 1 /\ generation' = 2
         /\ UNCHANGED <<opened, current, pending, owner, expired,
                        finished, duplicate, stale, leaked>>
Expire == /\ pending # 0 /\ ~expired /\ expired' = TRUE
          /\ UNCHANGED <<generation, opened, current, pending, owner,
                         finished, duplicate, stale, leaked>>

Finish(send) ==
    /\ finished' = IF send THEN finished \cup {pending} ELSE finished
    /\ duplicate' = (duplicate \/ (send /\ pending \in finished))
    /\ leaked' = (leaked \/ (send /\ owner # generation))

\* Rollbacks and forward updates both replace the active release. Only an
\* attempt from the same generation can write the next receipt. Losing the
\* write leaves a gap. An earlier receipt can never confirm the new release.
Switch ==
    /\ opened # 0 /\ current < 2
    /\ current' = current + 1 /\ opened' = 0
    /\ IF opened = generation THEN
          /\ Finish(pending # 0 /\ owner = generation)
          /\ pending' \in {0, current + 1} /\ owner' = generation
          /\ expired' = FALSE
       ELSE UNCHANGED <<pending, owner, expired, finished, duplicate, leaked>>
    /\ UNCHANGED <<generation, stale>>

\* Each ready daemon has its own version and folder. The folder was active
\* at startup and may have changed before the daemon observes the receipt.
Ready(folder, versionMatches) ==
    LET matched == folder = pending /\ versionMatches
        claim == expired \/ matched \/ (Fault = "stale" /\ versionMatches)
        send == claim /\ (owner = generation \/ Fault = "reset")
    IN /\ pending # 0
       /\ Finish(send)
       /\ stale' = (stale \/ (send /\ ~expired /\ (~matched \/ folder # current)))
       /\ pending' = IF (claim \/ owner # generation) /\ Fault # "duplicate"
                     THEN 0 ELSE pending
       /\ UNCHANGED <<generation, opened, current, owner, expired>>

Serve == \E folder \in 0..current, versionMatches \in BOOLEAN :
             Ready(folder, versionMatches)
Next == Begin \/ Cancel \/ Reset \/ Expire \/ Switch \/ Serve
Spec == Init /\ [][Next]_vars
AtMostOnce == ~duplicate
MatchingRelease == ~stale
SameInstall == ~leaked
===========================================================================
