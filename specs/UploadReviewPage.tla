------------------------ MODULE UploadReviewPage -------------------------
(*
 * One reviewed Forum thread, a reply, and a facet of that reply.
 * UploadReview checks consent and exact edits. Here all three are approved,
 * and the queue order is any permutation, including an updated thread that
 * moved behind its reply. A page is a prefix of the dispatchable rows in
 * queue order. It can shrink after a relay refusal. A retry restores the
 * source to the queue, not to a request already prepared without it.
 *
 * The relay accepts a request atomically. A missing receipt can leave the
 * sender with every row pending. Stop also covers an interrupted upload.
 * Blob handoff and row handoff both check for a missing pending ancestor.
 *)
EXTENDS Naturals, FiniteSets
CONSTANT Fault
VARIABLES pos, pending, held, page, phase, bad
vars == <<pos, pending, held, page, phase, bad>>

Rows == {"thread", "post", "facet"}
Parents(r) == CASE r = "thread" -> {}
                [] r = "post" -> {"thread"}
                [] OTHER -> {"thread", "post"}

Init ==
    /\ pos \in [Rows -> 1..3]
    /\ {pos[r] : r \in Rows} = 1..3
    /\ pending = Rows /\ held = {} /\ page = {}
    /\ phase = "idle" /\ bad = FALSE

\* The dispatch view filters before the size limit. For a facet whose two
\* ancestors are pending, the thread also has to precede the post.
Dispatch(r) ==
    /\ r \in pending \ held
    /\ \A p \in Parents(r) \cap pending : p \notin held /\ pos[p] < pos[r]
    /\ (r = "facet" /\ Parents(r) \subseteq pending /\ Fault # "order")
        => pos["thread"] < pos["post"]
Eligible == {r \in Rows : Dispatch(r)}
Prefix(n) == {r \in Eligible : pos[r] <= n}

\* Independent of the filter. A page cannot refer to a source unless an
\* earlier row contains it or a previous request already acknowledged it.
Complete(batch) ==
    \A r \in batch : \A p \in Parents(r) :
        p \notin pending \/ (p \in batch /\ pos[p] < pos[r])

Prepare(n) ==
    /\ phase = "idle" /\ Prefix(n) # {}
    /\ page' = Prefix(n) /\ phase' = "object"
    /\ UNCHANGED <<pos, pending, held, bad>>
Refuse(r) ==
    /\ r \in page
    /\ held' = held \cup {r} /\ page' = page \ {r}
    /\ UNCHANGED <<pos, pending, phase, bad>>
Retry(r) ==
    /\ r \in held /\ held' = held \ {r}
    /\ UNCHANGED <<pos, pending, page, phase, bad>>
Stop ==
    /\ page' = {} /\ phase' = "idle"
    /\ UNCHANGED <<pos, pending, held, bad>>

\* Permit::check_rows checks the sources in the actual request as well as
\* dispatch eligibility. The split fault trusts eligibility alone.
CanSend ==
    /\ page # {} /\ page \subseteq Eligible
    /\ Fault = "split" \/ (\A r \in page :
           (Parents(r) \cap pending) \subseteq page)
HandOff ==
    /\ phase \in {"object", "rows"} /\ CanSend
    /\ bad' = (bad \/ ~Complete(page))
    /\ IF phase = "object"
          THEN /\ phase' = "rows" /\ UNCHANGED <<pending, page>>
          ELSE /\ phase' = "idle" /\ pending' = pending \ page /\ page' = {}
    /\ UNCHANGED <<pos, held>>

Next ==
    \/ \E n \in 1..3 : Prepare(n)
    \/ \E r \in Rows : Refuse(r) \/ Retry(r)
    \/ HandOff \/ Stop

Spec == Init /\ [][Next]_vars
PageReady == \A n \in 1..3 : Complete(Prefix(n))
CanProgress == pending # {} /\ held = {} => Eligible # {}
ParentsFirst == ~bad
NeverDelivered == pending # {}
=========================================================================
