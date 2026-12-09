---------------------------- MODULE MissionClaimChain ----------------------------
(*
 * The claim chain of a kept mission at the relay: who may append which
 * version, move requests, and the device group's removals and app keys.
 *
 * Devices: hosts A (the mission's origin host), B, and X, which run sessions,
 * and the person's phone P. The app keys are a capability: P holds them at
 * the start, A may be granted them, and either may lose them. A removal
 * cascades to the devices the removed one added (A added P and X; P added B),
 * and A itself may be removed. The chain is a sequence of versions, each
 * appended by a conditional write on the head it names (version n + 1 names
 * version n). Authority is checked when a version is appended or a request
 * used, against the group as it is then:
 *   create   the first version, signed by the origin host, which holds it
 *   release  signed by the holder, an active member, naming the next host;
 *            caused by the person's "move now" or by a move request
 *   claim    after a release, signed by the host it names or the releaser,
 *            an active member
 *   force    signed by an active member holding the app keys, naming an
 *            active host
 * A move request is signed by a member holding the app keys, and names a
 * target and `base_n`, the chain length the person saw. The holder uses it
 * only if its signer is an active member with the app keys, its base is
 * the head, it has not expired, no cancel exists, and no release names it.
 * Any device may cancel here: looser than the design's rule (a device that
 * held the app keys when it signed), and safe, since a cancel only stops a
 * move. The relay accepts an owned row only from the head's holder, at the
 * head, while it is an active member. A move caused by a requirement a session wrote is never made.
 *
 * Assumptions, stated and not proved:
 *   A1  The relay follows its rules, with the group state current (except in
 *       the liars that drop one of its checks).
 *   A6  Whoever signs with the app keys is the person.
 *
 * Limits (not modelled): a kept device in a cascade; `replace` (a host's new
 * device id: the old id's claims are held by nobody); the origin host's
 * replaced device signing `create`; re-founding, and carrying claims across
 * it (not settled in the design); the group head each version carries; the
 * `runs_sessions` capability apart from membership; liveness (with no one
 * holding the app keys, a mission stays held by nobody).
 *
 * `Flaw` selects a liar configuration:
 *   "none"            the design as modelled
 *   "no_base"         a move request is used without checking `base_n`, so a
 *                     replayed request moves the mission again
 *   "ignore_cancel"   a cancelled or expired request is used
 *   "no_recheck"      a request's signer is checked only when it signs, not
 *                     when the request is used
 *   "any_create"      any member host may sign the first version
 *   "any_force"       the relay does not check the app keys at a force
 *   "claim_any"       any member may claim after a release
 *   "hostile_claim"   a member may claim over any head
 *   "unconditional"   an append is not conditional on the head, so two
 *                     versions take one number
 *   "removed_rows"    the relay accepts owned rows from a removed device
 *   "stale_rows"      the relay accepts owned rows at a stale claim
 *   "session_moves"   a requirement a session wrote causes a move
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
    MaxLen,    \* Bound on versions
    Flaw

Hosts == {"A", "B", "X"}
Phone == "P"
Devices == Hosts \cup {Phone}
Origin == "A"
AddedBy == [d \in Devices |-> CASE d = "P" -> "A" [] d = "X" -> "A"
                                  [] d = "B" -> "P" [] OTHER -> "none"]
NoReq == "none"

VARIABLES
    chain,     \* sequence of [n, kind, holder, signer, to, req, ok]
    members,   \* active members
    keys,      \* members holding the app keys
    req,       \* the move request: [base, to, signer, cancelled, expired, author]
    bad

vars == <<chain, members, keys, req, bad>>

NoRequest == [base |-> -1, to |-> "none", signer |-> "none", cancelled |-> FALSE,
              expired |-> FALSE, author |-> "none"]

Init ==
    /\ chain = <<>>
    /\ members = Devices
    /\ keys = {Phone}
    /\ req = NoRequest
    /\ bad = {}

Top == chain[Len(chain)]
HoldingKinds == {"create", "claim", "force"}
Holder == IF chain = <<>> THEN "none"
          ELSE IF Top.kind \in HoldingKinds THEN Top.holder ELSE "none"
KeyHolders == members \cap keys

\* Append a version at the next number. Under "unconditional" a second
\* version may take the head's own number (two writers raced).
AddVersion(v) ==
    /\ Len(chain) < MaxLen
    /\ \E n \in (IF Flaw = "unconditional" /\ chain # <<>> THEN {Len(chain), Len(chain) + 1}
                ELSE {Len(chain) + 1}) :
         chain' = Append(chain, [v EXCEPT !.n = n])

\* `ok` records whether the version meets its rule at append (a ghost).
V(kind, holder, signer, to, r, ok) ==
    [n |-> 0, kind |-> kind, holder |-> holder, signer |-> signer, to |-> to, req |-> r,
     ok |-> ok]

Create(h) ==
    /\ chain = <<>> /\ h \in members \cap Hosts
    /\ h = Origin \/ Flaw = "any_create"
    /\ AddVersion(V("create", h, h, "none", NoReq, h = Origin))
    /\ UNCHANGED <<members, keys, req, bad>>

\* A member holding the app keys writes the move request at the head it sees;
\* its author is the person, or (for "session_moves") a session's requirement.
Request(to, s, author) ==
    /\ req.base = -1 /\ chain # <<>> /\ to \in members \cap Hosts /\ s \in KeyHolders
    /\ req' = [base |-> Len(chain), to |-> to, signer |-> s, cancelled |-> FALSE,
               expired |-> FALSE, author |-> author]
    /\ UNCHANGED <<chain, members, keys, bad>>

CancelOrExpire(which) ==
    /\ req.base >= 0
    /\ req' = IF which = "cancel" THEN [req EXCEPT !.cancelled = TRUE]
              ELSE [req EXCEPT !.expired = TRUE]
    /\ UNCHANGED <<chain, members, keys, bad>>

Used == \E i \in 1..Len(chain) : chain[i].req = "r"

RequestUsable ==
    /\ req.base >= 0
    /\ req.base = Len(chain) /\ ~Used
    /\ ~req.cancelled /\ ~req.expired
    /\ req.signer \in KeyHolders
    /\ req.author = "person"

\* The holder releases to a host, by the person's "move now" or by the move
\* request.
Release(to, useReq) ==
    /\ chain # <<>> /\ Top.kind \in HoldingKinds /\ Holder \in members
    /\ to \in members \cap Hosts /\ to # Holder
    /\ useReq => /\ req.base >= 0 /\ req.to = to
                 /\ req.base = Len(chain) \/ Flaw = "no_base"
                 /\ ~Used \/ Flaw = "no_base"
                 /\ (~req.cancelled /\ ~req.expired) \/ Flaw = "ignore_cancel"
                 /\ req.signer \in KeyHolders \/ Flaw = "no_recheck"
                 /\ req.author = "person" \/ Flaw = "session_moves"
    /\ AddVersion(V("release", "none", Holder, to, IF useReq THEN "r" ELSE NoReq, TRUE))
    /\ bad' = bad \cup (IF useReq /\ ~RequestUsable /\ req.author = "person"
                        THEN {"request"} ELSE {})
                  \cup (IF useReq /\ req.author = "session" THEN {"self_move"} ELSE {})
    /\ UNCHANGED <<members, keys, req>>

ClaimRule(d) ==
    /\ Top.kind = "release" /\ d \in members
    /\ d = Top.to \/ d = Top.signer

Claim(d) ==
    /\ chain # <<>> /\ d \in members \cap Hosts
    /\ \/ ClaimRule(d)
       \/ Flaw = "claim_any" /\ Top.kind = "release"
       \/ Flaw = "hostile_claim"
    /\ AddVersion(V("claim", d, d, "none", NoReq, ClaimRule(d)))
    /\ UNCHANGED <<members, keys, req, bad>>

Force(s, to) ==
    /\ chain # <<>> /\ to \in members \cap Hosts /\ s \in Devices
    /\ s \in KeyHolders \/ (Flaw = "any_force" /\ s \in members)
    /\ AddVersion(V("force", to, s, to, NoReq, s \in KeyHolders))
    /\ UNCHANGED <<members, keys, req, bad>>

\* The person removes a device; the removal cascades to the devices it added.
Cascade(d) == {d} \cup {e \in Devices : AddedBy[e] = d}
              \cup {e \in Devices : AddedBy[e] \in {x \in Devices : AddedBy[x] = d}}
Remove(d) ==
    /\ d \in members
    /\ members' = members \ Cascade(d)
    /\ UNCHANGED <<chain, keys, req, bad>>

\* The app keys are granted to the Mac A, or revoked from a device.
Grant ==
    /\ Origin \in members /\ Origin \notin keys /\ KeyHolders # {}
    /\ keys' = keys \cup {Origin}
    /\ UNCHANGED <<chain, members, req, bad>>

Revoke(d) ==
    /\ d \in keys
    /\ keys' = keys \ {d}
    /\ UNCHANGED <<chain, members, req, bad>>

\* A device pushes an owned mission row at a claim it holds.
Push(d, n) ==
    /\ n \in 1..Len(chain)
    /\ chain[n].kind \in HoldingKinds /\ chain[n].holder = d
    /\ \/ n = Len(chain) /\ d \in members
       \/ Flaw = "stale_rows" /\ d \in members
       \/ Flaw = "removed_rows" /\ n = Len(chain)
    /\ bad' = bad \cup (IF d \notin members THEN {"removed_row"} ELSE {})
                  \cup (IF n # Len(chain) THEN {"stale_row"} ELSE {})
    /\ UNCHANGED <<chain, members, keys, req>>

Next ==
    \/ \E h \in Hosts : Create(h)
    \/ \E d \in Devices : Remove(d) \/ Revoke(d)
    \/ Grant
    \/ \E to \in Hosts, s \in Devices, a \in {"person", "session"} : Request(to, s, a)
    \/ \E w \in {"cancel", "expire"} : CancelOrExpire(w)
    \/ \E to \in Hosts, u \in BOOLEAN : Release(to, u)
    \/ \E d \in Hosts : Claim(d)
    \/ \E s \in Devices, to \in Hosts : Force(s, to)
    \/ \E d \in Hosts, n \in 1..MaxLen : Push(d, n)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ Len(chain) <= MaxLen
    /\ members \subseteq Devices
    /\ keys \subseteq Devices

\* Version numbers rise by one: one version per number.
ChainOrder ==
    \A i \in 1..Len(chain) : chain[i].n = i

\* The first version is signed by the origin host.
CreateByOrigin ==
    chain # <<>> => chain[1].signer = Origin

\* Every force was signed by an active member holding the app keys when it
\* was appended.
ForceByKeyHolder ==
    \A i \in 1..Len(chain) : chain[i].kind = "force" => chain[i].ok

\* Every holder after the first follows from the rules: a claim by the host
\* its release names or the releaser, or a force by a key holder.
HoldersByRule ==
    \A i \in 2..Len(chain) :
        chain[i].kind \in {"claim", "force"} =>
            /\ chain[i].ok
            /\ chain[i].kind = "claim" =>
                 /\ chain[i - 1].kind = "release"
                 /\ chain[i].signer \in {chain[i - 1].to, chain[i - 1].signer}

\* A move request causes at most one release, only at its base, never after
\* a cancel or its expiry, and only while its signer holds the app keys.
RequestOnce ==
    "request" \notin bad

\* No move is caused by a requirement a session wrote.
NoSelfMove ==
    "self_move" \notin bad

\* The relay accepts no owned row from a removed device.
RemovedHoldsNothing ==
    "removed_row" \notin bad

\* Every owned row the relay accepts is pushed at the head claim.
RowsOnlyAtHead ==
    "stale_row" \notin bad
=============================================================================
