--------------------------- MODULE InPlaceRotation ---------------------------
(*
 * Formal TLA+ specification of Vapor's in-place PTY swap protocol.
 *
 * One walk over distinct replacement accounts. The wrapper ends the walk on a
 * repeated grant. The reducer emits the exclusion list. Staging and finalizing
 * split one reducer input into two model steps. Prompt order is checked in Rust.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    PromptIds,      \* Finite set of prompt identifiers (e.g., {"p1", "p2"})
    MaxEpoch,       \* Upper bound on swap_epoch for finite TLC model checking
    RecycleFailedToken,  \* Progress check abstracts a released token back to a free slot.
    Flaw,                \* "none", "retire_typed" or "repeat_candidate"
    MaxLeaseToken    \* Upper bound on LeaseToken for finite TLC model checking

NoLease == 0
LeaseTokens == 1..MaxLeaseToken

 \* Account identities are interchangeable. Number them in grant order within
 \* a walk. The initially serving account is never a candidate.
Candidates == 1..(MaxLeaseToken - 1)

Phases == {
    "running",
    "looking_for_account",
    "staging_replacement",
    "awaiting_admission",
    "confirming_original",
    "swapping_in_place",
    "withdrawing"
}

Dispositions == {
    "none",
    "committed",
    "retired",
    "released_independent"
}

VARIABLES
    phase,                          \* Current RotationPhase
    swap_epoch,                     \* Current SwapEpoch (monotonic)
    prev_swap_epoch,                \* Previous SwapEpoch (for invariant check)
    active_lease,                   \* Active child LeaseToken (or NoLease)
    pending_lease,                  \* Replacement child LeaseToken (or NoLease)
    tried,                          \* Distinct candidates in this walk
    next_lease_token,               \* Fresh handle outside the progress check
    queued_prompts,                 \* Prompts queued and awaiting delivery
    delivered_prompts,              \* Prompts delivered to an active child
    all_queued_ever,                \* Ghost set of every prompt ever queued
    replacement_typed,              \* TRUE iff user typed in replacement before commit/withdraw
    original_stopped,               \* TRUE iff original child was stopped on last commit
    last_check_still_limited,       \* Result of OriginalCheckResult
    last_check_transcript_advanced, \* Result of OriginalCheckResult
    last_check_quota_renewed,       \* Result of OriginalCheckResult
    last_replacement_disposition    \* Disposition of the most recent replacement

vars == <<
    phase,
    swap_epoch,
    prev_swap_epoch,
    active_lease,
    pending_lease,
    next_lease_token,
    tried,
    queued_prompts,
    delivered_prompts,
    all_queued_ever,
    replacement_typed,
    original_stopped,
    last_check_still_limited,
    last_check_transcript_advanced,
    last_check_quota_renewed,
    last_replacement_disposition
>>

-----------------------------------------------------------------------------
(* Initial State *)

Init ==
    /\ phase = "running"
    /\ swap_epoch = 0
    /\ prev_swap_epoch = 0
    /\ active_lease = 1
    /\ pending_lease = NoLease
    /\ next_lease_token = 2
    /\ tried = {}
    /\ queued_prompts = {}
    /\ delivered_prompts = {}
    /\ all_queued_ever = {}
    /\ replacement_typed = FALSE
    /\ original_stopped = FALSE
    /\ last_check_still_limited = FALSE
    /\ last_check_transcript_advanced = FALSE
    /\ last_check_quota_renewed = FALSE
    /\ last_replacement_disposition = "none"

-----------------------------------------------------------------------------
(* Actions matching `RotationInput` in `crates/vapor-core/src/contracts.rs` *)

\* Action: limit_detected
\* Active child hits a provider rate/quota limit while running.
LimitDetected ==
    /\ phase = "running"
    /\ phase' = "looking_for_account"
    /\ prev_swap_epoch' = swap_epoch
    /\ original_stopped' = FALSE
    /\ replacement_typed' = FALSE
    /\ last_replacement_disposition' = "none"
    /\ UNCHANGED <<
        tried,
        swap_epoch, active_lease, pending_lease, next_lease_token,
        queued_prompts, delivered_prompts, all_queued_ever,
        last_check_still_limited, last_check_transcript_advanced,
        last_check_quota_renewed
       >>

\* Action: replacement_leased
\* `vapord` grants a lease for a replacement account; begin staging.
ReplacementLeased ==
    /\ phase = "looking_for_account"
    /\ pending_lease = NoLease
    /\ next_lease_token <= MaxLeaseToken
    /\ tried # Candidates
    /\ tried' = tried \cup {Cardinality(tried) + 1}
    /\ phase' = "staging_replacement"
    /\ pending_lease' = next_lease_token
    /\ next_lease_token' = next_lease_token + 1
    /\ prev_swap_epoch' = swap_epoch
    /\ replacement_typed' = FALSE
    /\ UNCHANGED <<
        swap_epoch, active_lease, queued_prompts, delivered_prompts,
        all_queued_ever, original_stopped, last_check_still_limited,
        last_check_transcript_advanced, last_check_quota_renewed,
        last_replacement_disposition
       >>

\* Internal step: replacement staged and spawned, now awaiting admission.
StageCompleted ==
    /\ phase = "staging_replacement"
    /\ pending_lease # NoLease
    /\ phase' = "awaiting_admission"
    /\ prev_swap_epoch' = swap_epoch
    /\ UNCHANGED <<
        tried,
        swap_epoch, active_lease, pending_lease, next_lease_token,
        queued_prompts, delivered_prompts, all_queued_ever,
        replacement_typed, original_stopped, last_check_still_limited,
        last_check_transcript_advanced, last_check_quota_renewed,
        last_replacement_disposition
       >>

\* Action: no_account_available
\* No eligible replacement account exists in the pool; withdraw back to running.
NoAccountAvailable ==
    /\ phase = "looking_for_account"
    /\ pending_lease = NoLease
    /\ phase' = "withdrawing"
    /\ prev_swap_epoch' = swap_epoch
    /\ UNCHANGED <<
        tried,
        swap_epoch, active_lease, pending_lease, next_lease_token,
        queued_prompts, delivered_prompts, all_queued_ever,
        replacement_typed, original_stopped, last_check_still_limited,
        last_check_transcript_advanced, last_check_quota_renewed,
        last_replacement_disposition
       >>

\* Action: replacement_admitted
\* Replacement child accepted the handoff prompt; verify original before stopping it.
ReplacementAdmitted ==
    /\ phase \in {"staging_replacement", "awaiting_admission"}
    /\ pending_lease # NoLease
    /\ phase' = "confirming_original"
    /\ prev_swap_epoch' = swap_epoch
    /\ UNCHANGED <<
        tried,
        swap_epoch, active_lease, pending_lease, next_lease_token,
        queued_prompts, delivered_prompts, all_queued_ever,
        replacement_typed, original_stopped, last_check_still_limited,
        last_check_transcript_advanced, last_check_quota_renewed,
        last_replacement_disposition
       >>

\* A late timeout or limit can race the final check of the original.
Cleanup(destination) ==
    /\ phase' = destination
    /\ prev_swap_epoch' = swap_epoch
    /\ pending_lease' = NoLease
    /\ original_stopped' = FALSE
    /\ last_replacement_disposition' =
        IF pending_lease = NoLease THEN "none"
        ELSE IF replacement_typed /\ Flaw # "retire_typed" THEN "released_independent"
        ELSE "retired"
    /\ replacement_typed' = FALSE
    /\ tried' = IF destination = "running" \/ Flaw = "repeat_candidate" THEN {} ELSE tried
    /\ next_lease_token' =
        IF RecycleFailedToken /\ pending_lease # NoLease THEN pending_lease ELSE next_lease_token
    /\ UNCHANGED <<
        swap_epoch, active_lease,
        queued_prompts, delivered_prompts, all_queued_ever,
        last_check_still_limited, last_check_transcript_advanced,
        last_check_quota_renewed
       >>

ReplacementLimited ==
    /\ phase \in {"staging_replacement", "awaiting_admission", "confirming_original"}
    /\ pending_lease # NoLease
    /\ Cleanup("looking_for_account")

ReplacementTimedOut ==
    /\ phase \in {"staging_replacement", "awaiting_admission", "confirming_original"}
    /\ pending_lease # NoLease
    /\ Cleanup("looking_for_account")

\* Action: replacement_user_typed
\* User typed directly into the replacement before commit (`KeepTypedReplacement`).
\* Once typed, the replacement can only be promoted or released independently.
ReplacementUserTyped ==
    /\ phase \in {"staging_replacement", "awaiting_admission", "confirming_original"}
    /\ pending_lease # NoLease
    /\ replacement_typed' = TRUE
    /\ phase' = phase
    /\ prev_swap_epoch' = swap_epoch
    /\ UNCHANGED <<
        tried,
        swap_epoch, active_lease, pending_lease, next_lease_token,
        queued_prompts, delivered_prompts, all_queued_ever,
        original_stopped, last_check_still_limited,
        last_check_transcript_advanced, last_check_quota_renewed,
        last_replacement_disposition
       >>

\* Action: original_check_result
\* Re-check original child immediately before stopping it (`NoStaleOriginalStop`).
\* Only enters `swapping_in_place` when still_limited /\ ~transcript_advanced /\ ~quota_renewed.
OriginalCheckResult(still_limited, transcript_advanced, quota_renewed) ==
    /\ phase = "confirming_original"
    /\ pending_lease # NoLease
    /\ last_check_still_limited' = still_limited
    /\ last_check_transcript_advanced' = transcript_advanced
    /\ last_check_quota_renewed' = quota_renewed
    /\ prev_swap_epoch' = swap_epoch
    /\ IF still_limited /\ ~transcript_advanced /\ ~quota_renewed /\ swap_epoch < MaxEpoch
       THEN phase' = "swapping_in_place"
       ELSE phase' = "withdrawing"
    /\ UNCHANGED <<
        tried,
        swap_epoch, active_lease, pending_lease, next_lease_token,
        queued_prompts, delivered_prompts, all_queued_ever,
        replacement_typed, original_stopped,
        last_replacement_disposition
       >>

\* Internal step: commit the in-place PTY swap.
\* Stops original, increments swap_epoch, promotes pending_lease, delivers queued prompts.
CommitSwap ==
    /\ phase = "swapping_in_place"
    /\ pending_lease # NoLease
    /\ swap_epoch < MaxEpoch
    /\ phase' = "running"
    /\ prev_swap_epoch' = swap_epoch
    /\ swap_epoch' = swap_epoch + 1
    /\ active_lease' = pending_lease
    /\ pending_lease' = NoLease
    /\ delivered_prompts' = delivered_prompts \cup queued_prompts
    /\ queued_prompts' = {}
    /\ original_stopped' = TRUE
    /\ last_replacement_disposition' = "committed"
    /\ replacement_typed' = FALSE
    /\ tried' = {}
    /\ UNCHANGED <<
        next_lease_token, all_queued_ever,
        last_check_still_limited, last_check_transcript_advanced,
        last_check_quota_renewed
       >>

CompleteWithdraw ==
    /\ phase = "withdrawing"
    /\ Cleanup("running")

\* Action: user_queued_prompt
\* User queues a prompt at any phase; it must never be lost across commit or withdraw.
UserQueuedPrompt(p) ==
    /\ p \in PromptIds
    \* Duplicate IDs already in the queue leave it intact. The validator checks
    \* the first payload wins and verifies delivery order on commit.
    /\ (p \notin all_queued_ever \/ p \in queued_prompts)
    /\ queued_prompts' = queued_prompts \cup {p}
    /\ all_queued_ever' = all_queued_ever \cup {p}
    /\ prev_swap_epoch' = swap_epoch
    /\ UNCHANGED <<
        tried,
        phase, swap_epoch, active_lease, pending_lease, next_lease_token,
        delivered_prompts, replacement_typed, original_stopped,
        last_check_still_limited, last_check_transcript_advanced,
        last_check_quota_renewed, last_replacement_disposition
       >>

\* Normal delivery of queued prompts when running and idle.
DeliverQueuedWhileRunning ==
    /\ phase = "running"
    /\ queued_prompts # {}
    /\ delivered_prompts' = delivered_prompts \cup queued_prompts
    /\ queued_prompts' = {}
    /\ prev_swap_epoch' = swap_epoch
    /\ UNCHANGED <<
        tried,
        phase, swap_epoch, active_lease, pending_lease, next_lease_token,
        all_queued_ever, replacement_typed, original_stopped,
        last_check_still_limited, last_check_transcript_advanced,
        last_check_quota_renewed, last_replacement_disposition
       >>

-----------------------------------------------------------------------------
(* Next-state relation and Specification *)

Next ==
    \/ LimitDetected
    \/ ReplacementLeased
    \/ StageCompleted
    \/ NoAccountAvailable
    \/ ReplacementAdmitted
    \/ ReplacementLimited
    \/ ReplacementTimedOut
    \/ ReplacementUserTyped
    \/ \E sl, ta, qr \in BOOLEAN : OriginalCheckResult(sl, ta, qr)
    \/ CommitSwap
    \/ CompleteWithdraw
    \/ \E p \in PromptIds : UserQueuedPrompt(p)
    \/ DeliverQueuedWhileRunning

Spec == Init /\ [][Next]_vars

\* Each continuously enabled group eventually answers. A withdrawal counts as
\* completion. No assumption of a healthy provider, a successful swap or a clock.
AnswerRequest == ReplacementLeased \/ NoAccountAvailable
AnswerAdmission == ReplacementAdmitted \/ ReplacementLimited \/ ReplacementTimedOut
AnswerOriginal == \E a, b, c \in BOOLEAN : OriginalCheckResult(a, b, c)
FinishStep == CommitSwap \/ CompleteWithdraw
Responsive == Spec /\ WF_vars(AnswerRequest) /\ WF_vars(AnswerAdmission)
                   /\ WF_vars(AnswerOriginal) /\ WF_vars(FinishStep)
BackToRunning == (phase # "running") ~> (phase = "running")

-----------------------------------------------------------------------------
(* Safety Invariants *)

TypeOK ==
    /\ phase \in Phases
    /\ swap_epoch \in 0..MaxEpoch
    /\ prev_swap_epoch \in 0..MaxEpoch
    /\ active_lease \in LeaseTokens
    /\ pending_lease \in LeaseTokens \cup {NoLease}
    /\ next_lease_token \in 1..(MaxLeaseToken + 1)
    /\ tried \subseteq Candidates
    /\ (phase = "running" => tried = {})
    /\ queued_prompts \subseteq PromptIds
    /\ delivered_prompts \subseteq PromptIds
    /\ all_queued_ever \subseteq PromptIds
    /\ replacement_typed \in BOOLEAN
    /\ original_stopped \in BOOLEAN
    /\ last_check_still_limited \in BOOLEAN
    /\ last_check_transcript_advanced \in BOOLEAN
    /\ last_check_quota_renewed \in BOOLEAN
    /\ last_replacement_disposition \in Dispositions

\* Original is NEVER stopped if transcript_advanced \/ quota_renewed \/ ~still_limited.
NoStaleOriginalStop ==
    original_stopped =>
        (last_check_still_limited /\ ~last_check_transcript_advanced /\ ~last_check_quota_renewed)

\* A typed lease stays typed until promoted or released independently.
KeepTypedReplacement ==
    [][ (pending_lease # NoLease /\ replacement_typed) =>
        ( \/ (pending_lease' = pending_lease /\ replacement_typed')
          \/ (pending_lease' = NoLease /\
              IF phase = "swapping_in_place"
              THEN active_lease' = pending_lease /\ last_replacement_disposition' = "committed"
              ELSE last_replacement_disposition' = "released_independent")
        )
      ]_vars

\* Queued prompt set is never dropped on commit or withdraw.
NoLostQueuedPrompts ==
    all_queued_ever = (queued_prompts \cup delivered_prompts)

\* Swap epoch only increments by 1 on commit, never decreases.
MonotonicSwapEpoch ==
    /\ swap_epoch >= prev_swap_epoch
    /\ swap_epoch - prev_swap_epoch <= 1

\* Temporal action property: swap_epoch never decreases and only increments from swapping_in_place.
MonotonicSwapEpochStep ==
    [][
        /\ swap_epoch' >= swap_epoch
        /\ (swap_epoch' > swap_epoch =>
            (phase = "swapping_in_place" /\ swap_epoch' = swap_epoch + 1))
    ]_vars

=============================================================================
