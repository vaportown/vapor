---------------------------- MODULE InboxDelivery ----------------------------
(*
 * Copyright 2026 XTE Industries LLC
 * SPDX-License-Identifier: FSL-1.1-MIT
 *
 * Formal TLA+ specification of session inbox delivery across `vapord`,
 * `vapor-store`, and the session wrapper (`Inbox` and `InboxWatch`).
 *
 * Senders queue one-line messages by idempotency key (`INSERT OR IGNORE`).
 * While a wrapper is running, idle, not rotating, and clear of active
 * dialogs, approval prompts, and human drafts, it claims the oldest
 * deliverable queued message. At claim time (`plan_inbox`), any queued
 * message superseded by a newer message of the same source is settled
 * untyped as `"superseded"` before a message is handed to the wrapper.
 *
 * Delivery is at least once: a claimed message stays `"claimed"` in the
 * daemon store until the wrapper settles it or the two-minute claim TTL
 * (`INBOX_CLAIM_SECS`) returns it to `"queued"` with `offered_before = TRUE`.
 * Before pressing Enter, the wrapper pastes text, waits for complete echo
 * confirmation on screen, and rechecks active dialog, approval, and draft
 * guards. Rotation (`client_replaced`) retires any message mid-typing and
 * leaves untyped messages waiting. Wrapper crashes discard volatile wrapper
 * state, and claim expiry recovers unsettled claims back to `"queued"`.
 *
 * `Flaw` selects negative-control mutants checked by `specs/check.sh`:
 * - "none": faithful model; all safety and liveness properties hold.
 * - "typeIntoDialog": drops the active dialog/approval/draft guard before
 *   typing text or pressing Enter; violates `NoTypeIntoGuard`.
 * - "skipSupersession": skips claim-time supersession in `plan_inbox`;
 *   violates `NoSupersededTyped`.
 * - "lostClaim": drops an unsettled claimed message on wrapper crash instead
 *   of retaining it for claim expiry; violates `AtLeastOnceAccounting`.
 * - "noExpiry": disables the two-minute claim expiry recovery path;
 *   violates `EventuallySettled`.
 *)

EXTENDS FiniteSets, Naturals

CONSTANT Flaw

Messages == {1, 2}
\* Message 2 supersedes message 1 (for example, a pull request merge notice
\* superseding an earlier check failure notice on the same landing).
Supersedes(newer, older) == newer = 2 /\ older = 1

DbStates == {"absent", "queued", "claimed", "delivered", "superseded", "failed", "lost"}
SettledStates == {"delivered", "superseded", "failed"}
WrapperPhases == {"idle", "waiting", "typed", "echoed", "submitted", "settling"}
Outcomes == {"none", "delivered", "failed"}

VARIABLES
    db_state,           \* [Messages -> DbStates] daemon store row state
    offered_before,     \* [Messages -> BOOLEAN] claim expired at least once
    claim_expired,      \* BOOLEAN: active claim reached 2-minute TTL
    wrapper_up,         \* BOOLEAN: wrapper process is running
    rotating,           \* BOOLEAN: in-place account rotation is underway
    w_msg,              \* Messages \cup {0}: message held by wrapper (0 = none)
    w_phase,            \* WrapperPhases: wrapper delivery stage
    w_outcome,          \* Outcomes: settled outcome pending HTTP report
    claimed_superseded, \* BOOLEAN: ghost flag set if Claim handed out a superseded message
    typed_under_guard,  \* BOOLEAN: ghost latch if typing or Enter bypassed a UI guard
    typed_superseded,   \* BOOLEAN: ghost latch if a superseded message was typed
    dialog,             \* BOOLEAN: modal dialog or launch question active
    approval,           \* BOOLEAN: approval prompt active
    draft               \* BOOLEAN: human draft text or recent typing active

vars == <<
    db_state, offered_before, claim_expired,
    wrapper_up, rotating, w_msg, w_phase, w_outcome,
    claimed_superseded, typed_under_guard, typed_superseded,
    dialog, approval, draft
>>

-----------------------------------------------------------------------------
(* Helper predicates *)

GuardActive == dialog \/ approval \/ draft

IsSuperseded(m) ==
    \E s \in Messages : Supersedes(s, m) /\ db_state[s] # "absent"

ActiveClaims == {m \in Messages : db_state[m] = "claimed"}

-----------------------------------------------------------------------------
(* Initial state *)

Init ==
    /\ db_state = [m \in Messages |-> "absent"]
    /\ offered_before = [m \in Messages |-> FALSE]
    /\ claim_expired = FALSE
    /\ wrapper_up = TRUE
    /\ rotating = FALSE
    /\ w_msg = 0
    /\ w_phase = "idle"
    /\ w_outcome = "none"
    /\ claimed_superseded = FALSE
    /\ typed_under_guard = FALSE
    /\ typed_superseded = FALSE
    /\ dialog = FALSE
    /\ approval = FALSE
    /\ draft = FALSE

-----------------------------------------------------------------------------
(* Actions *)

\* Queue message `m` by idempotency key (`INSERT OR IGNORE`).
\* Re-queuing a key already recorded in the store changes nothing.
Queue(m) ==
    IF db_state[m] = "absent"
    THEN /\ db_state' = [db_state EXCEPT ![m] = "queued"]
         /\ UNCHANGED <<offered_before, claim_expired, wrapper_up, rotating,
                        w_msg, w_phase, w_outcome, claimed_superseded,
                        typed_under_guard, typed_superseded, dialog, approval, draft>>
    ELSE UNCHANGED vars

\* Two-minute claim deadline (`INBOX_CLAIM_SECS`) elapses on an active claim.
ClaimTimeout ==
    /\ ActiveClaims # {}
    /\ ~claim_expired
    /\ claim_expired' = TRUE
    /\ UNCHANGED <<db_state, offered_before, wrapper_up, rotating,
                   w_msg, w_phase, w_outcome, claimed_superseded,
                   typed_under_guard, typed_superseded, dialog, approval, draft>>

\* Expired claims return to `"queued"` and record `offered_before = TRUE`.
ExpireClaim ==
    /\ Flaw # "noExpiry"
    /\ claim_expired
    /\ ActiveClaims # {}
    /\ LET m == CHOOSE k \in ActiveClaims : TRUE
       IN /\ db_state' = [db_state EXCEPT ![m] = "queued"]
          /\ offered_before' = [offered_before EXCEPT ![m] = TRUE]
    /\ claim_expired' = FALSE
    /\ UNCHANGED <<wrapper_up, rotating, w_msg, w_phase, w_outcome,
                   claimed_superseded, typed_under_guard, typed_superseded,
                   dialog, approval, draft>>

\* Wrapper polls `GET /v1/sessions/{id}/inbox` while idle and unblocked.
\* `plan_inbox` first settles superseded queued messages untyped, then hands
\* over the oldest remaining queued message.
Claim ==
    /\ wrapper_up
    /\ ~rotating
    /\ w_phase = "idle"
    /\ ~GuardActive
    /\ ActiveClaims = {}
    /\ \E m \in Messages : db_state[m] = "queued"
    /\ LET after_plan ==
               IF Flaw = "skipSupersession"
               THEN db_state
               ELSE [m \in Messages |->
                        IF db_state[m] = "queued" /\ IsSuperseded(m)
                        THEN "superseded"
                        ELSE db_state[m]]
           remaining == {m \in Messages : after_plan[m] = "queued"}
       IN IF remaining = {}
          THEN /\ db_state' = after_plan
               /\ w_msg' = 0
               /\ w_phase' = "idle"
               /\ claimed_superseded' = FALSE
          ELSE LET pick == CHOOSE m \in remaining : \A k \in remaining : m <= k
               IN /\ db_state' = [after_plan EXCEPT ![pick] = "claimed"]
                  /\ w_msg' = pick
                  /\ w_phase' = "waiting"
                  /\ claimed_superseded' = IsSuperseded(pick)
    /\ claim_expired' = FALSE
    /\ UNCHANGED <<offered_before, wrapper_up, rotating, w_outcome,
                   typed_under_guard, typed_superseded, dialog, approval, draft>>

\* Wrapper pastes sanitized message text into the empty composer.
TypeText ==
    /\ wrapper_up
    /\ ~rotating
    /\ w_phase = "waiting"
    /\ (~GuardActive \/ Flaw = "typeIntoDialog")
    /\ w_phase' = "typed"
    /\ typed_under_guard' = (typed_under_guard \/ GuardActive)
    /\ typed_superseded' = (typed_superseded \/ claimed_superseded \/ db_state[w_msg] = "superseded")
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, w_outcome, claimed_superseded, dialog, approval, draft>>

\* Terminal screen echoes the complete pasted draft (`PromptEcho::Complete`).
EchoComplete ==
    /\ wrapper_up
    /\ ~rotating
    /\ w_phase = "typed"
    /\ ~GuardActive
    /\ w_phase' = "echoed"
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, w_outcome, claimed_superseded, typed_under_guard,
                   typed_superseded, dialog, approval, draft>>

\* Echo wait times out (`enter_by`), or a dialog, approval, or draft appears
\* before Enter is pressed; settle as `left_in_editor` (`"failed"`).
AbortTyping ==
    /\ wrapper_up
    /\ ~rotating
    /\ \/ w_phase = "typed"
       \/ (w_phase = "echoed" /\ GuardActive)
    /\ w_phase' = "settling"
    /\ w_outcome' = "failed"
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, claimed_superseded, typed_under_guard, typed_superseded,
                   dialog, approval, draft>>

\* Wrapper presses Enter after complete echo confirmation with guards clear.
PressEnter ==
    /\ wrapper_up
    /\ ~rotating
    /\ w_phase = "echoed"
    /\ (~GuardActive \/ Flaw = "typeIntoDialog")
    /\ w_phase' = "submitted"
    /\ typed_under_guard' = (typed_under_guard \/ GuardActive)
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, w_outcome, claimed_superseded, typed_superseded,
                   dialog, approval, draft>>

\* Client begins work or clears the composer after Enter (`InboxSettle::SENT`).
ConfirmSent ==
    /\ wrapper_up
    /\ ~rotating
    /\ w_phase = "submitted"
    /\ w_phase' = "settling"
    /\ w_outcome' = "delivered"
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, claimed_superseded, typed_under_guard, typed_superseded,
                   dialog, approval, draft>>

\* Enter grace elapses without confirmation (`left_in_editor` or `unconfirmed`).
SubmitUnconfirmed ==
    /\ wrapper_up
    /\ ~rotating
    /\ w_phase = "submitted"
    /\ w_phase' = "settling"
    /\ w_outcome' = "failed"
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, claimed_superseded, typed_under_guard, typed_superseded,
                   dialog, approval, draft>>

\* Wrapper posts `POST /v1/sessions/{id}/inbox/{message}` to settle the claim.
\* A slow wrapper may also settle a claim that already timed back to `"queued"`.
Settle ==
    /\ wrapper_up
    /\ w_phase = "settling"
    /\ db_state' =
        IF db_state[w_msg] \in {"queued", "claimed"}
        THEN [db_state EXCEPT ![w_msg] = w_outcome]
        ELSE db_state
    /\ claim_expired' =
        IF db_state[w_msg] = "claimed" THEN FALSE ELSE claim_expired
    /\ w_msg' = 0
    /\ w_phase' = "idle"
    /\ w_outcome' = "none"
    /\ claimed_superseded' = FALSE
    /\ UNCHANGED <<offered_before, wrapper_up, rotating,
                   typed_under_guard, typed_superseded, dialog, approval, draft>>

\* In-place account rotation starts (`Inbox::client_replaced`): a message already
\* being typed to the old client is settled as `"failed"`; an untyped waiting
\* message waits for the replacement client.
StartRotation ==
    /\ wrapper_up
    /\ ~rotating
    /\ rotating' = TRUE
    /\ IF w_phase \in {"typed", "echoed", "submitted"}
       THEN /\ w_phase' = "settling"
            /\ w_outcome' = "failed"
       ELSE UNCHANGED <<w_phase, w_outcome>>
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up,
                   w_msg, claimed_superseded, typed_under_guard, typed_superseded,
                   dialog, approval, draft>>

FinishRotation ==
    /\ wrapper_up
    /\ rotating
    /\ rotating' = FALSE
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up,
                   w_msg, w_phase, w_outcome, claimed_superseded,
                   typed_under_guard, typed_superseded, dialog, approval, draft>>

\* Wrapper crashes before settling: volatile state is wiped. The daemon store
\* retains the `"claimed"` row until expiry (except under `Flaw = "lostClaim"`).
WrapperCrash ==
    /\ wrapper_up
    /\ wrapper_up' = FALSE
    /\ rotating' = FALSE
    /\ db_state' =
        IF Flaw = "lostClaim" /\ w_msg # 0 /\ db_state[w_msg] = "claimed"
        THEN [db_state EXCEPT ![w_msg] = "lost"]
        ELSE db_state
    /\ claim_expired' =
        IF Flaw = "lostClaim" /\ w_msg # 0 /\ db_state[w_msg] = "claimed"
        THEN FALSE
        ELSE claim_expired
    /\ w_msg' = 0
    /\ w_phase' = "idle"
    /\ w_outcome' = "none"
    /\ claimed_superseded' = FALSE
    /\ UNCHANGED <<offered_before, typed_under_guard, typed_superseded,
                   dialog, approval, draft>>

WrapperRestart ==
    /\ ~wrapper_up
    /\ wrapper_up' = TRUE
    /\ UNCHANGED <<db_state, offered_before, claim_expired, rotating,
                   w_msg, w_phase, w_outcome, claimed_superseded,
                   typed_under_guard, typed_superseded, dialog, approval, draft>>

\* Active UI guard transitions: modal dialog, approval prompt, or user draft.
ToggleDialog ==
    /\ dialog' = ~dialog
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, w_phase, w_outcome, claimed_superseded,
                   typed_under_guard, typed_superseded, approval, draft>>

ToggleApproval ==
    /\ approval' = ~approval
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, w_phase, w_outcome, claimed_superseded,
                   typed_under_guard, typed_superseded, dialog, draft>>

ToggleDraft ==
    /\ draft' = ~draft
    /\ UNCHANGED <<db_state, offered_before, claim_expired, wrapper_up, rotating,
                   w_msg, w_phase, w_outcome, claimed_superseded,
                   typed_under_guard, typed_superseded, dialog, approval>>

Next ==
    \/ \E m \in Messages : Queue(m)
    \/ ClaimTimeout
    \/ ExpireClaim
    \/ Claim
    \/ TypeText
    \/ EchoComplete
    \/ AbortTyping
    \/ PressEnter
    \/ ConfirmSent
    \/ SubmitUnconfirmed
    \/ Settle
    \/ StartRotation
    \/ FinishRotation
    \/ WrapperCrash
    \/ WrapperRestart
    \/ ToggleDialog
    \/ ToggleApproval
    \/ ToggleDraft

Fairness ==
    /\ WF_vars(ClaimTimeout)
    /\ WF_vars(ExpireClaim)
    /\ WF_vars(Claim)
    /\ WF_vars(TypeText)
    /\ WF_vars(EchoComplete)
    /\ WF_vars(AbortTyping)
    /\ WF_vars(PressEnter)
    /\ WF_vars(ConfirmSent)
    /\ WF_vars(Settle)

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
(* Safety invariants and action properties *)

TypeOK ==
    /\ db_state \in [Messages -> DbStates]
    /\ offered_before \in [Messages -> BOOLEAN]
    /\ claim_expired \in BOOLEAN
    /\ wrapper_up \in BOOLEAN
    /\ rotating \in BOOLEAN
    /\ w_msg \in Messages \cup {0}
    /\ w_phase \in WrapperPhases
    /\ w_outcome \in Outcomes
    /\ claimed_superseded \in BOOLEAN
    /\ typed_under_guard \in BOOLEAN
    /\ typed_superseded \in BOOLEAN
    /\ dialog \in BOOLEAN
    /\ approval \in BOOLEAN
    /\ draft \in BOOLEAN
    /\ (w_phase = "idle") <=> (w_msg = 0)
    /\ (w_phase = "settling") <=> (w_outcome # "none")

\* At most one message holds an active daemon claim at a time.
AtMostOneClaim ==
    Cardinality(ActiveClaims) <= 1

\* No message is typed or submitted while a dialog, approval prompt, or draft is active.
NoTypeIntoGuard ==
    ~typed_under_guard

\* No superseded message is typed after supersession is observable at claim time
\* or after it has been settled as superseded.
NoSupersededTyped ==
    /\ ~typed_superseded
    /\ \A m \in Messages : db_state[m] = "superseded" => w_msg # m

\* At-least-once accounting: no queued message is silently lost on wrapper crash
\* before settle, and any message held by a live wrapper remains tracked.
AtLeastOnceAccounting ==
    /\ \A m \in Messages : db_state[m] \in {"absent", "queued", "claimed"} \cup SettledStates
    /\ w_msg # 0 => (wrapper_up /\ db_state[w_msg] \in {"queued", "claimed"})

\* Once a message is settled (delivered, superseded, or failed), neither duplicate
\* queuing nor late actions can change its settled state.
SettledIsFinal ==
    [][\A m \in Messages : db_state[m] \in SettledStates => db_state'[m] = db_state[m]]_vars

-----------------------------------------------------------------------------
(* Liveness *)

\* Once an idle wrapper without rotation, dialogs, approval prompts, or user drafts
\* stays up and fair actions run, every queued message (including any non-superseded
\* message whose earlier claim expired after a crash) eventually settles.
EventuallySettled ==
    (<>[](wrapper_up /\ ~rotating /\ ~GuardActive)) =>
        <>[](\A m \in Messages : db_state[m] \in {"absent"} \cup SettledStates)

=============================================================================
