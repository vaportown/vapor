--------------------------- MODULE UploadReview ----------------------------
(*
 * One category and one coalescing record. The queue can start empty or
 * contain an old record. Two versions and three decisions suffice for an
 * edit during review, an edit during a PUT, or pause/regrant with a stale
 * helper. The immutable account pin is A. B presents a different identity.
 *
 * A preview token stands for the queue revision, head, and policy nonce.
 * The real helper rechecks at entry to each network operation. The send
 * transition is that handoff, not arrival at the service. A response may
 * still arrive after pause. Restart discards volatile state only.
 *)
\* spec[verify sync.sealed.companion-cutover]
EXTENDS Naturals

CONSTANT Fault
VARIABLES row, policy, preview, account, cutoff, staged, progress, intended,
          violation
vars == <<row, policy, preview, account, cutoff, staged, progress, intended,
          violation>>

NoPlan == [revision |-> 0, source |-> 0]
Blank == [revision |-> 0, through |-> 0, queued |-> FALSE,
          future |-> FALSE, skip |-> FALSE]
Revision == <<row, policy.revision, cutoff>>
Init ==
    /\ row \in 0..1
    /\ policy = Blank
    /\ preview = <<>>
    /\ account = "A"
    /\ cutoff = FALSE
    /\ staged = NoPlan
    /\ progress = "idle"
    /\ intended = [canSend |-> FALSE, private |-> FALSE]
    /\ violation = "none"

ReadPreview ==
    /\ preview' = Revision
    /\ UNCHANGED <<row, policy, account, cutoff, staged, progress, intended, violation>>

Decide(q,f) ==
    /\ policy.revision < 3 /\ ~cutoff /\ preview # <<>>
    /\ (Fault = "stale" \/ preview = Revision)
    /\ policy' = [revision |-> policy.revision+1, through |-> row,
                   queued |-> q, future |-> f,
                   skip |-> row # 0 /\ ~q /\ f /\ Fault # "skip"]
    /\ intended' = [canSend |-> q, private |-> row # 0 /\ ~q]
    /\ violation' = IF preview # Revision THEN "stale" ELSE violation
    /\ preview' = <<>>
    /\ UNCHANGED <<row, account, cutoff, staged, progress>>

Edit ==
    /\ row < 2
    /\ row' = row+1
    /\ intended' = [intended EXCEPT !.canSend = policy.future /\ ~intended.private]
    /\ UNCHANGED <<policy, preview, account, cutoff, staged, progress, violation>>

Pause ==
    /\ policy.revision < 3
    /\ policy' = [Blank EXCEPT !.revision = policy.revision+1]
    /\ intended' = [intended EXCEPT !.canSend = FALSE]
    /\ UNCHANGED <<row, preview, account, cutoff, staged, progress, violation>>

ChangeIdentity ==
    /\ account = "A"
    /\ account' = "B"
    /\ UNCHANGED <<row, policy, preview, cutoff, staged, progress, intended, violation>>

EndLegacy ==
    /\ ~cutoff
    /\ cutoff' = TRUE
    /\ UNCHANGED <<row, policy, preview, account, staged, progress, intended, violation>>

Selected ==
    /\ row # 0 /\ ~policy.skip
    /\ IF row <= policy.through THEN policy.queued ELSE policy.future

Prepare ==
    /\ Selected /\ ~cutoff /\ account = "A"
    /\ progress = "idle"
    /\ staged' = [revision |-> policy.revision, source |-> row]
    /\ progress' = "put"
    /\ UNCHANGED <<row, policy, preview, account, cutoff, intended, violation>>

Current ==
    /\ Selected
    /\ (Fault = "identity" \/ account = "A")
    /\ (Fault = "cut" \/ ~cutoff)
    /\ (Fault = "generation" \/ staged.revision = policy.revision)
    /\ (Fault = "replacement" \/ staged.source = row)

HandOff ==
    /\ progress \in {"put", "post"}
    /\ (Fault = progress \/ Current)
    /\ violation' = CASE cutoff -> "cut"
                      [] account # "A" -> "identity"
                      [] ~intended.canSend -> "unapproved"
                      [] staged.source # row -> "replacement"
                      [] staged.revision # policy.revision -> "generation"
                      [] OTHER -> violation
    /\ progress' = IF progress = "put" THEN "post" ELSE "sent"
    /\ UNCHANGED <<row, policy, preview, account, cutoff, staged, intended>>

Restart ==
    /\ staged' = NoPlan /\ preview' = <<>> /\ progress' = "idle"
    /\ UNCHANGED <<row, policy, account, cutoff, intended, violation>>

Next == ReadPreview \/ (\E q,f \in BOOLEAN: Decide(q,f))
        \/ Edit \/ Pause \/ ChangeIdentity \/ EndLegacy
        \/ Prepare \/ HandOff \/ Restart

Spec == Init /\ [][Next]_vars
FreshChoice == violation # "stale"
OnlyApproved == violation # "unapproved"
ExactRow == violation # "replacement"
SameIdentity == violation # "identity"
SameGrant == violation # "generation"
CutoverStops == violation # "cut"
NeverDelivered == progress # "sent"
=============================================================================
