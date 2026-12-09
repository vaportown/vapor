---------------------------- MODULE MissionClaimChain ----------------------------
(*
 * The claim chain of a kept mission at the relay: who may append which
 * version, move requests, and removed devices.
 *
 * Devices: hosts A (the mission's origin host), B, and X, which run sessions,
 * and the person's phone P, which holds the app keys. The chain is a sequence
 * of versions, each appended by a conditional write on the head it names
 * (version n + 1 names version n). The relay checks the signer and the kind:
 *   create   the first version, signed by the origin host, which holds it
 *   release  signed by the holder, naming the next host; caused by the
 *            person's "move now" or by a move request
 *   claim    after a release, signed by the host it names or the releaser
 *   force    signed by the person, naming a host that runs sessions
 * A move request names a target and `base_n`, the chain length the person
 * saw; the holder uses it only if its signer is a member with app keys, its
 * base is the head, it has not expired, no cancel exists, and no release
 * names it. A device the person removed has no bearer: the relay refuses its
 * appends and its owned rows. A move caused by a requirement a session wrote
 * is never made.
 *
 * Assumptions, stated and not proved: the relay follows its rules (A1, except
 * in the liars that drop one of its checks); whoever signs with the app keys
 * is the person (A6).
 *
 * `Flaw` selects a liar configuration:
 *   "none"            the design as modelled
 *   "no_base"         a move request is used without checking `base_n`, so a
 *                     replayed request moves the mission again
 *   "ignore_cancel"   a cancelled or expired request is used
 *   "any_create"      any member host may sign the first version
 *   "any_force"       a host may sign a force
 *   "unconditional"   an append is not conditional on the head, so two
 *                     versions take one number
 *   "removed_rows"    the relay accepts owned rows from a removed device
 *   "session_moves"   a requirement a session wrote causes a move
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    MaxLen,    \* Bound on versions
    Flaw

Hosts == {"A", "B", "X"}
Person == "P"
Origin == "A"
ReqIds == {"r1"}
NoReq == "none"

VARIABLES
    chain,     \* sequence of [n, kind, holder, signer, to, req]
    members,   \* hosts with a bearer
    reqs,      \* move requests: [id |-> [base, to, cancelled, expired, author]]
    rows,      \* an owned row was accepted
    bad

vars == <<chain, members, reqs, rows, bad>>

NoRequest == [base |-> -1, to |-> "none", cancelled |-> FALSE, expired |-> FALSE,
              author |-> "none"]

Init ==
    /\ chain = <<>>
    /\ members = Hosts
    /\ reqs = [r \in ReqIds |-> NoRequest]
    /\ rows = FALSE
    /\ bad = {}

Top == chain[Len(chain)]
HoldingKinds == {"create", "claim", "force"}
Holder == IF chain = <<>> THEN "none"
          ELSE IF Top.kind \in HoldingKinds THEN Top.holder ELSE "none"

\* Append a version at the next number. Under "unconditional" a second
\* version may take the head's own number (two writers raced).
AddVersion(v) ==
    /\ Len(chain) < MaxLen
    /\ \E n \in (IF Flaw = "unconditional" /\ chain # <<>> THEN {Len(chain), Len(chain) + 1}
                ELSE {Len(chain) + 1}) :
         chain' = Append(chain, [v EXCEPT !.n = n])

V(kind, holder, signer, to, req) ==
    [n |-> 0, kind |-> kind, holder |-> holder, signer |-> signer, to |-> to, req |-> req]

Create(h) ==
    /\ chain = <<>> /\ h \in members
    /\ h = Origin \/ Flaw = "any_create"
    /\ AddVersion(V("create", h, h, "none", NoReq))
    /\ UNCHANGED <<members, reqs, rows, bad>>

\* The person writes a move request at the head it sees; the request's
\* author is the person, or (for "session_moves") a session's requirement.
Request(r, to, author) ==
    /\ reqs[r].base = -1 /\ chain # <<>> /\ to \in members
    /\ author \in {"person", "session"}
    /\ reqs' = [reqs EXCEPT ![r] = [base |-> Len(chain), to |-> to, cancelled |-> FALSE,
                                    expired |-> FALSE, author |-> author]]
    /\ UNCHANGED <<chain, members, rows, bad>>

CancelOrExpire(r, which) ==
    /\ reqs[r].base >= 0
    /\ reqs' = [reqs EXCEPT ![r] = IF which = "cancel" THEN [@ EXCEPT !.cancelled = TRUE]
                                   ELSE [@ EXCEPT !.expired = TRUE]]
    /\ UNCHANGED <<chain, members, rows, bad>>

Used(r) == \E i \in 1..Len(chain) : chain[i].req = r

\* The holder releases to a host, by the person's "move now" (no request) or
\* by a move request.
Release(to, r) ==
    /\ chain # <<>> /\ Top.kind \in HoldingKinds /\ Holder \in members
    /\ to \in members /\ to # Holder
    /\ IF r = NoReq THEN TRUE
       ELSE /\ reqs[r].base >= 0 /\ reqs[r].to = to
            /\ reqs[r].base = Len(chain) \/ Flaw = "no_base"
            /\ (~reqs[r].cancelled /\ ~reqs[r].expired) \/ Flaw = "ignore_cancel"
            /\ ~Used(r) \/ Flaw = "no_base"
            /\ reqs[r].author = "person" \/ Flaw = "session_moves"
    /\ AddVersion(V("release", "none", Holder, to, r))
    /\ bad' = bad \cup
              (IF r # NoReq /\ (reqs[r].base # Len(chain) \/ Used(r) \/ reqs[r].cancelled
                                \/ reqs[r].expired)
               THEN {"request"} ELSE {})
              \cup (IF r # NoReq /\ reqs[r].author = "session" THEN {"self_move"} ELSE {})
    /\ UNCHANGED <<members, reqs, rows>>

Claim(d) ==
    /\ chain # <<>> /\ Top.kind = "release" /\ d \in members
    /\ d = Top.to \/ d = Top.signer
    /\ AddVersion(V("claim", d, d, "none", NoReq))
    /\ UNCHANGED <<members, reqs, rows, bad>>

Force(signer, to) ==
    /\ chain # <<>> /\ to \in members
    /\ signer = Person \/ (Flaw = "any_force" /\ signer \in members)
    /\ AddVersion(V("force", to, signer, to, NoReq))
    /\ UNCHANGED <<members, reqs, rows, bad>>

\* The person removes a host: its bearer is deleted.
Remove(h) ==
    /\ h \in members /\ h # Origin
    /\ members' = members \ {h}
    /\ UNCHANGED <<chain, reqs, rows, bad>>

\* A device pushes an owned mission row at the claim it believes it holds.
Push(d, n) ==
    /\ n \in 1..Len(chain)
    /\ chain[n].kind \in HoldingKinds /\ chain[n].holder = d
    /\ \/ /\ n = Len(chain) /\ d \in members
       \/ Flaw = "removed_rows" /\ d \notin members
    /\ rows' = TRUE
    /\ bad' = IF d \notin members THEN bad \cup {"removed_row"} ELSE bad
    /\ UNCHANGED <<chain, members, reqs>>

Next ==
    \/ \E h \in Hosts : Create(h) \/ Remove(h)
    \/ \E r \in ReqIds, to \in Hosts, a \in {"person", "session"} : Request(r, to, a)
    \/ \E r \in ReqIds, w \in {"cancel", "expire"} : CancelOrExpire(r, w)
    \/ \E to \in Hosts, r \in ReqIds \cup {NoReq} : Release(to, r)
    \/ \E d \in Hosts : Claim(d)
    \/ \E s \in Hosts \cup {Person}, to \in Hosts : Force(s, to)
    \/ \E d \in Hosts, n \in 1..MaxLen : Push(d, n)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ Len(chain) <= MaxLen
    /\ members \subseteq Hosts

\* Version numbers rise by one: one version per number.
ChainOrder ==
    \A i \in 1..Len(chain) : chain[i].n = i

\* Every force is signed by the person.
ForceOnlyByPerson ==
    \A i \in 1..Len(chain) : chain[i].kind = "force" => chain[i].signer = Person

\* The first version is signed by the origin host.
CreateByOrigin ==
    chain # <<>> => chain[1].signer = Origin

\* A move request causes at most one release, only at its base, and never
\* after a cancel or its expiry.
RequestOnce ==
    "request" \notin bad

\* No move is caused by a requirement a session wrote.
NoSelfMove ==
    "self_move" \notin bad

\* A removed device gets no owned row accepted.
RemovedHoldsNothing ==
    "removed_row" \notin bad
=============================================================================
