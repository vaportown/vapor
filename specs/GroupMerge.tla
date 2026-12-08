----------------------------- MODULE GroupMerge -----------------------------
(*
 * Merging a fork of the signed group state.
 *
 * The group state is a chain of signed versions. The relay stores them with
 * compare-and-set on the head, but a relay that lies, or two members acting
 * at once, can leave several versions on one parent, so the versions form a
 * tree. Each version adds the new device X or removes a member, and a removal
 * starts a new epoch (a new sync key). Every member then computes one state
 * from all the heads it holds.
 *
 * The devices: A and B are honest; R and Z may be stolen, so they sign
 * whatever helps an attacker, on any version the relay shows them. A version
 * is valid when its signer is active in the state its parent produces.
 * Behaviours enumerate every tree of up to `MaxVersions` valid versions.
 *
 * `Rule` selects the merge:
 *   "two_heads"     the rule for two heads: start from the common ancestor;
 *                   a version is void when the other branch removes its signer,
 *                   and so is every version below it on its branch; members are
 *                   the additions minus the removals of the versions left.
 *   "procedure"     the eight-step procedure over all heads: a version counts
 *                   when its signer was active at the common ancestor or was
 *                   added by a counted version; every counted removal holds;
 *                   an addition is void when its signer is removed.
 *   "concurrent"    proposed: removals by devices active at the ancestor count,
 *                   and so do removals by a device whose own addition stands;
 *                   an addition is void only when a removal of its signer did
 *                   not descend from it.
 * `EpochNames` selects how sealed data names its epoch: "number" (the epoch
 * counter) or "version" (the hash of the version that made the key, with every
 * branch's keys sealed to the members that remain at the merge).
 *
 * Abstracted away: signatures (a version's signer is its author; Tamarin
 * group.spthy covers forgery), capabilities, the recovery key, incarnations,
 * and merge versions themselves (the state is computed over the heads; two
 * members that compute the same state from the same heads sign the same
 * content, which a hash-ordered dedupe settles).
 *)
EXTENDS Integers, FiniteSets

CONSTANTS Rule, EpochNames, MaxVersions

Honest == {"A", "B"}
Stealable == {"R", "Z"}
Genesis == Honest \cup Stealable
Devices == Genesis \cup {"X"}

VARIABLE V   \* Set of versions [id, parent, signer, kind, target]
vars == <<V>>

Ids == {v.id : v \in V} \cup {0}
Ver(i) == CHOOSE v \in V : v.id = i

RECURSIVE Path(_)
Path(i) == IF i = 0 THEN {0} ELSE {i} \cup Path(Ver(i).parent)

RECURSIVE Linear(_)
Linear(i) ==
    IF i = 0 THEN Genesis
    ELSE LET p == Linear(Ver(i).parent) IN
         IF Ver(i).kind = "add" THEN p \cup {Ver(i).target}
         ELSE p \ {Ver(i).target}

\* The epoch counter on a path: one more for every removal.
EpochNum(i) == Cardinality({j \in Path(i) \ {0} : Ver(j).kind = "remove"})
\* The version that made the epoch in force at i (0 for genesis).
EpochMaker(i) ==
    LET R == {j \in Path(i) \ {0} : Ver(j).kind = "remove"}
    IN IF R = {} THEN 0 ELSE CHOOSE j \in R : \A k \in R : k <= j

Heads == {i \in Ids : ~\E v \in V : v.parent = i}
Lca(H) == LET C == {i \in Ids : \A h \in H : i \in Path(h)}
          IN CHOOSE i \in C : \A j \in C : j <= i

Init == V = {}

Sign(s, p, kind, t) ==
    LET st == Linear(p)
        id == Cardinality(V) + 1
    IN /\ Cardinality(V) < MaxVersions
       /\ p \in Ids
       /\ s \in st
       /\ IF kind = "add" THEN t = "X" /\ t \notin st
          ELSE t \in st /\ t # s
       /\ V' = V \cup {[id |-> id, parent |-> p, signer |-> s, kind |-> kind,
                        target |-> t]}

Next == \E s \in Devices, p \in 0..MaxVersions, t \in Devices,
           kind \in {"add", "remove"} : Sign(s, p, kind, t)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Merge rules.

Below(c) == {i \in Ids : i # c /\ c \in Path(i)}
Removes(S) == {Ver(i).target : i \in {j \in S : Ver(j).kind = "remove"}}
Adds(S) == {Ver(i).target : i \in {j \in S : Ver(j).kind = "add"}}

TwoHeads ==
    LET hs == Heads
        h1 == CHOOSE h \in hs : TRUE
        h2 == CHOOSE h \in hs : h # h1
        c == Lca(hs)
        B1 == Path(h1) \ Path(c)
        B2 == Path(h2) \ Path(c)
        VoidIn(B, other) ==
            {i \in B : \E u \in B : u \in Path(i) /\ Ver(u).signer \in Removes(other)}
        Live == (B1 \ VoidIn(B1, B2)) \cup (B2 \ VoidIn(B2, B1))
    IN (Linear(c) \cup Adds(Live)) \ Removes(Live)

\* The eight-step procedure, steps 2 to 5. X is the only device that can be
\* added, so one round of "added by a counted version" reaches the fixpoint.
Procedure ==
    LET c == Lca(Heads)
        D == Below(c)
        C0 == {i \in D : Ver(i).signer \in Linear(c)}
        C1 == C0 \cup {i \in D : Ver(i).signer \in Adds(C0)}
        Rm == Removes(C1)
        Kept == {i \in C1 : Ver(i).kind = "add" /\ Ver(i).signer \notin Rm}
    IN (Linear(c) \cup Adds(Kept)) \ Rm

\* An addition stands unless a removal of its signer did not descend from it.
AddStands(i, Rems) ==
    \A w \in Rems : Ver(w).target = Ver(i).signer => i \in Path(w)

Concurrent ==
    LET c == Lca(Heads)
        D == Below(c)
        R0 == {i \in D : Ver(i).kind = "remove" /\ Ver(i).signer \in Linear(c)}
        A0 == {i \in D : Ver(i).kind = "add" /\ Ver(i).signer \in Linear(c)
                         /\ AddStands(i, R0)}
        R1 == R0 \cup {i \in D : Ver(i).kind = "remove" /\ Ver(i).signer \in Adds(A0)}
        A1 == {i \in A0 : AddStands(i, R1)}
    IN (Linear(c) \cup Adds(A1)) \ Removes(R1)

Merged ==
    IF Rule = "two_heads" THEN TwoHeads
    ELSE IF Rule = "procedure" THEN Procedure ELSE Concurrent

\* The two-head rule is defined only for two heads.
Applies == Cardinality(Heads) >= 2 /\ (Rule = "two_heads" => Cardinality(Heads) = 2)

-----------------------------------------------------------------------------
\* Properties, judged against the truth the person intends.

c0 == Lca(Heads)
\* Members a person could have meant: active at the ancestor, or added by one
\* whose addition no concurrent removal of the signer voids.
Trusted ==
    Linear(c0) \cup
    {Ver(i).target : i \in {j \in Below(c0) :
        /\ Ver(j).kind = "add" /\ Ver(j).signer \in Linear(c0)
        /\ \A w \in Below(c0) : (Ver(w).kind = "remove" /\ Ver(w).target = Ver(j).signer)
                                   => j \in Path(w)}}

\* A removal signed by a trusted member sticks after the merge.
RemovalsStick ==
    Applies =>
        \A i \in Below(c0) :
            (Ver(i).kind = "remove" /\ Ver(i).signer \in Trusted) => Ver(i).target \notin Merged

\* A removal that an honest member signed sticks: a stolen device it removed
\* never comes back, whatever the stolen devices sign on other branches.
StolenStaysOut ==
    Applies =>
        \A i \in Below(c0) :
            (Ver(i).kind = "remove" /\ Ver(i).signer \in Honest) => Ver(i).target \notin Merged

\* The same, for an honest signer that no version removes: no other branch
\* can void its removal by voiding a version above it.
NoRevival ==
    Applies =>
        \A i \in Below(c0) :
            (/\ Ver(i).kind = "remove" /\ Ver(i).signer \in Honest
             /\ Ver(i).signer \notin Removes(Below(c0)))
                => Ver(i).target \notin Merged

\* An honest member leaves only through a removal a trusted member signed.
OnlyTrustedRemove ==
    Applies =>
        \A d \in Honest \cap Linear(c0) :
            d \notin Merged =>
                \E i \in Below(c0) : /\ Ver(i).kind = "remove" /\ Ver(i).target = d
                                   /\ Ver(i).signer \in Trusted

\* An addition signed concurrently with a removal of its signer has no effect.
NoAddByRemoved ==
    Applies => \A d \in Merged : d \in Trusted

\* An addition that every removal of its signer had seen survives the merge,
\* unless a trusted member removed the device it added.
SeenAddStands ==
    Applies =>
        \A d \in Trusted \ Linear(c0) :
            (~\E i \in Below(c0) : Ver(i).kind = "remove" /\ Ver(i).target = d
                                  /\ Ver(i).signer \in Trusted) => d \in Merged

\* Data a member sealed on one branch opens for every honest member that
\* remains after the merge, on any other branch: the epoch name finds the key.
\* With epoch numbers, two branches that both rotate make two keys under one
\* number, and a member holding the other one cannot open the data.
NoSilentEpochDrop ==
    Applies =>
        \A h1, h2 \in Heads :
            (h1 # h2 /\ \E d \in Honest : d \in Merged) =>
                \/ EpochNames = "version"
                \/ EpochNum(h1) # EpochNum(h2)
                \/ EpochMaker(h1) = EpochMaker(h2)
=============================================================================
