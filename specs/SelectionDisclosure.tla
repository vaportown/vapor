------------------------- MODULE SelectionDisclosure -------------------------
EXTENDS Naturals

(* One local person's selected passage, one immutable request, one enrolled
   wrapper generation. Concurrent claimers serialize at the SQLite commit.
   The durable start precedes release of the passage; loss of the connection
   after that boundary can leave the eventual outcome unknowable. *)
CONSTANTS RetryUnknown, SkipHandoffCheck
VARIABLES phase, current, holding, sealed, releases, consent, staleRelease

vars == <<phase, current, holding, sealed, releases, consent, staleRelease>>
Init == /\ phase = "prepared" /\ current = TRUE /\ holding = FALSE
        /\ sealed = FALSE /\ releases = 0 /\ consent = FALSE /\ staleRelease = FALSE

Confirm == /\ phase = "prepared" /\ current
           /\ phase' = "queued" /\ consent' = TRUE
           /\ UNCHANGED <<current, holding, sealed, releases, staleRelease>>
Start == /\ phase = "queued" /\ current /\ ~sealed
         /\ phase' = "unknown" /\ holding' = TRUE
         /\ UNCHANGED <<current, sealed, releases, consent, staleRelease>>
Release == /\ phase = "unknown" /\ holding /\ (current \/ SkipHandoffCheck) /\ ~sealed
           /\ holding' = FALSE /\ releases' = releases + 1 /\ staleRelease' = ~current
           /\ UNCHANGED <<phase, current, sealed, consent>>
Crash == /\ holding /\ holding' = FALSE
         /\ UNCHANGED <<phase, current, sealed, releases, consent, staleRelease>>
Withdraw == /\ current /\ current' = FALSE
            /\ UNCHANGED <<phase, holding, sealed, releases, consent, staleRelease>>
Refuse == /\ phase \in {"prepared", "queued"}
          /\ phase' = "refused" /\ sealed' = TRUE
          /\ UNCHANGED <<current, holding, releases, consent, staleRelease>>
Observe == /\ phase = "unknown" /\ ~holding /\ current /\ ~sealed /\ releases > 0
           /\ phase' \in {"delivered", "refused", "unknown"} /\ sealed' = TRUE
           /\ UNCHANGED <<current, holding, releases, consent, staleRelease>>
Recover == /\ phase \in {"prepared", "queued", "unknown"}
           /\ phase' = "unknown" /\ sealed' = TRUE /\ holding' = FALSE /\ current' = FALSE
           /\ UNCHANGED <<releases, consent, staleRelease>>
Retry == /\ RetryUnknown /\ phase = "unknown" /\ ~holding /\ ~sealed
         /\ phase' = "queued"
         /\ UNCHANGED <<current, holding, sealed, releases, consent, staleRelease>>
Next == Confirm \/ Start \/ Release \/ Crash \/ Withdraw \/ Refuse \/ Observe \/ Recover \/ Retry
Spec == Init /\ [][Next]_vars
AtMostOneRelease == releases <= 1
AuthorityAtRelease == ~staleRelease
RequiresConsent == releases = 0 \/ consent
CompletedAfterRelease == phase # "delivered" \/ (sealed /\ releases = 1)
=============================================================================
