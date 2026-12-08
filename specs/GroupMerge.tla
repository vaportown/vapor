----------------------------- MODULE GroupMerge -----------------------------
(*
 * Merging forks of the signed group state.
 *
 * The group state is a set of signed versions. Each version names its
 * parents: one for a change (add a device, remove a member), several for a
 * merge version. The relay stores them with compare-and-set on the head, but
 * a relay that lies, or members acting at once, can leave several versions on
 * one parent, so the versions form a graph with several heads. Every member
 * computes one state from the versions it holds; a merge version records
 * that computation over its parents, and merges of merge versions can leave
 * several latest common ancestors.
 *
 * Devices: A and B follow the rules; the devices in `Stealable` may be stolen;
 * the devices in `Addable` may join. Behaviours enumerate every graph of up to
 * `MaxVersions` versions, any device signing any valid version on any
 * parents it could hold. A version is valid when its signer is a member in
 * the state its parents produce.
 *
 * A state is a member set and, for each device, the members that added it.
 * A removal names the devices the removed member added that the remover keeps
 * (the remover keeps itself); with `Cascade`, every other device whose adders
 * are all removed leaves with it (a stolen device's puppets do not outlive it).
 *
 * `Rule` selects the merge of a set of heads P:
 *   "two_heads"   the first rule, for two heads: a version is void when the
 *                 other branch removes its signer, and so is every version
 *                 below it on its branch.
 *   "procedure"   the eight-step procedure: a version counts when its signer
 *                 was a member at the common ancestor or was added by a
 *                 counted version; every counted removal holds; an addition is
 *                 void when its signer is removed.
 *   "concurrent"  removals by members at the ancestor count, and removals by
 *                 a device whose own addition stands; an addition is void when
 *                 a removal of its signer did not descend from it.
 *   "ancestor"    proposed: authority comes from the fork point only. A
 *                 version's fork point is the base of it and every version
 *                 concurrent with it: the state at their latest common
 *                 ancestor, or the merge of their latest common ancestors when
 *                 there are several. A removal counts when its signer was a
 *                 member at its fork point, and every counted removal stands;
 *                 a removal signed by a device added on a branch is void and is
 *                 issued again after the merge. An addition stands when its
 *                 signer was a member at its fork point or was added by a
 *                 standing addition above it, and every counted removal of its
 *                 signer descends from it. No step depends on a result over
 *                 removals, so there is no fixed point and one answer.
 *   "ancestor_base"  a mutant of "ancestor" that judges every version at
 *                 the merge's base instead of its own fork point.
 *   "ancestor_unseen"  a mutant of "ancestor" in which an addition stands
 *                 even when a removal of its signer had not seen it.
 * `EpochNames` = "number" names an epoch by a counter, which two branches
 * can both use; naming by version hash is unique by construction.
 *
 * Abstracted away: signatures (Tamarin group.spthy covers forgery),
 * capabilities, the recovery key, incarnations, and the hash order that keeps
 * one of two merge versions (two merges over the same parents are both kept
 * here and merged again).
 *)
EXTENDS Integers, FiniteSets

CONSTANTS Rule, EpochNames, Stealable, Addable, Merges, Cascade, MaxVersions

Honest == {"A", "B"}
Genesis == Honest \cup Stealable
Devices == Genesis \cup Addable
NoAdders == [d \in Devices |-> {}]
Gen == [mem |-> Genesis, by |-> NoAdders]

VARIABLE V   \* Set of versions [id, parents, signer, kind, target, keep, path, st]
vars == <<V>>

Ids == {v.id : v \in V} \cup {0}
Ver(i) == CHOOSE v \in V : v.id = i

\* Each version stores its ancestors and the state it produces, computed once
\* when it is signed (a version never changes).
Path(i) == IF i = 0 THEN {0} ELSE Ver(i).path
Before(a, b) == a # b /\ a \in Path(b)
Antichain(S) == \A a, b \in S : ~Before(a, b)
Heads == {i \in Ids : ~\E v \in V : i \in v.parents}

Removes(S) == {Ver(i).target : i \in {j \in S : Ver(j).kind = "remove"}}
Adds(S) == {Ver(i).target : i \in {j \in S : Ver(j).kind = "add"}}
AddsIn(S) == {j \in S : Ver(j).kind = "add"}
RemovalsIn(S) == {j \in S : Ver(j).kind = "remove"}

\* Devices that leave with a set of removals, each a pair <<target, kept>>:
\* a member whose adders include a removed target that did not keep it, and
\* no member outside the removed set; then, in a second round, members whose
\* adders all left, unless every removal kept them.
Cascaded(st, mem, Rs) ==
    LET C == {r[1] : r \in Rs}
        r1 == C \cup {d \in mem : /\ \E r \in Rs : r[1] \in st.by[d] /\ d \notin r[2]
                                  /\ st.by[d] \cap (mem \ C) = {}}
        \* A device added only by devices that went in the first round goes
        \* too: a keep names devices its removal's target added, not theirs.
        r2 == r1 \cup {d \in mem : st.by[d] \cap (r1 \ C) # {} /\ st.by[d] \cap (mem \ r1) = {}}
    IN IF Cascade THEN r2 ELSE C

Apply(st, v) ==
    IF v.kind = "add"
    THEN [mem |-> st.mem \cup {v.target},
          by |-> [st.by EXCEPT ![v.target] = @ \cup {v.signer}]]
    ELSE [mem |-> st.mem \ Cascaded(st, st.mem, {<<v.target, v.keep \cup {v.signer}>>}), by |-> st.by]

RECURSIVE MergeState(_)

State(i) == IF i = 0 THEN Gen ELSE Ver(i).st

CA(P) == {c \in Ids : \A p \in P : c \in Path(p)}
MCA(P) == {c \in CA(P) : ~\E c2 \in CA(P) : Before(c, c2)}
BaseOf(P) ==
    IF Cardinality(MCA(P)) = 1 THEN State(CHOOSE c \in MCA(P) : TRUE)
    ELSE MergeState(MCA(P))
DOf(P) == (UNION {Path(p) : p \in P}) \ CA(P)

\* The proposed rule. Every version in the merged history is judged at its
\* own fork point: the base of its parents and every version concurrent with
\* it (for a version with none, the state its parents produce).
Conc(G, u) == {x \in G : x # u /\ ~Before(x, u) /\ ~Before(u, x)}
ForkMembers(G, u) == BaseOf(Ver(u).parents \cup Conc(G, u)).mem

Auth1(P, G, u) == IF Rule = "ancestor_base" THEN BaseOf(P).mem ELSE ForkMembers(G, u)

Ancestor(P) ==
    LET G == (UNION {Path(p) : p \in P}) \ {0}
        Rm == {w \in RemovalsIn(G) : Ver(w).signer \in Auth1(P, G, w)}
        Seen(a) == Rule = "ancestor_unseen"
                   \/ \A w \in Rm : Ver(w).target = Ver(a).signer => a \in Path(w)
        \* Standing additions, by distance from the fork point (signers chain
        \* at most through the two addable devices).
        S0 == {a \in AddsIn(G) : Ver(a).signer \in Auth1(P, G, a) /\ Seen(a)}
        S1 == S0 \cup {a \in AddsIn(G) : Seen(a) /\
                         \E a0 \in S0 : Ver(a0).target = Ver(a).signer /\ Before(a0, a)}
        S2 == S1 \cup {a \in AddsIn(G) : Seen(a) /\
                         \E a1 \in S1 : Ver(a1).target = Ver(a).signer /\ Before(a1, a)}
        mem0 == Genesis \cup Adds(S2)
        by0 == [d \in Devices |-> {Ver(a).signer : a \in {x \in S2 : Ver(x).target = d}}]
        \* A removal holds unless a standing addition of the same device
        \* descends from it (the device was added again afterwards).
        Holds == {w \in Rm : ~\E a \in S2 : Ver(a).target = Ver(w).target /\ Before(w, a)}
        pairs == {<<Ver(w).target, Ver(w).keep \cup {Ver(w).signer}>> : w \in Holds}
        gone == Cascaded([mem |-> mem0, by |-> by0], mem0, pairs)
    IN [mem |-> mem0 \ gone, by |-> by0]

TwoHeads(P) ==
    LET h1 == CHOOSE h \in P : TRUE
        h2 == CHOOSE h \in P : h # h1
        base == BaseOf(P)
        B1 == Path(h1) \ CA(P)
        B2 == Path(h2) \ CA(P)
        VoidIn(B, other) ==
            {i \in B : \E u \in B : u \in Path(i) /\ Ver(u).signer \in Removes(other)}
        Live == (B1 \ VoidIn(B1, B2)) \cup (B2 \ VoidIn(B2, B1))
    IN [mem |-> (base.mem \cup Adds(Live)) \ Removes(Live), by |-> base.by]

Procedure(P) ==
    LET base == BaseOf(P)
        D == DOf(P)
        C0 == {i \in D : Ver(i).signer \in base.mem}
        C1 == C0 \cup {i \in D : Ver(i).signer \in Adds(C0)}
        C2 == C1 \cup {i \in D : Ver(i).signer \in Adds(C1)}
        Rm == Removes(C2)
        Kept == {i \in AddsIn(C2) : Ver(i).signer \notin Rm}
    IN [mem |-> (base.mem \cup Adds(Kept)) \ Rm, by |-> base.by]

AddStands(i, Rems) ==
    \A w \in Rems : Ver(w).target = Ver(i).signer => i \in Path(w)

Concurrent(P) ==
    LET base == BaseOf(P)
        D == DOf(P)
        R0 == {i \in RemovalsIn(D) : Ver(i).signer \in base.mem}
        A0 == {i \in AddsIn(D) : Ver(i).signer \in base.mem /\ AddStands(i, R0)}
        R1 == R0 \cup {i \in RemovalsIn(D) : Ver(i).signer \in Adds(A0)}
        A1 == {i \in A0 : AddStands(i, R1)}
    IN [mem |-> (base.mem \cup Adds(A1)) \ Removes(R1), by |-> base.by]

MergeState(P) ==
    IF Rule = "two_heads" THEN TwoHeads(P)
    ELSE IF Rule = "procedure" THEN Procedure(P)
    ELSE IF Rule = "concurrent" THEN Concurrent(P)
    ELSE Ancestor(P)

\* The state a member computes from all the heads it holds.
Final == IF Cardinality(Heads) = 1 THEN State(CHOOSE h \in Heads : TRUE)
         ELSE MergeState(Heads)

Init == V = {}

Add(st, s, P, kind, t, keep) ==
    LET v0 == [id |-> Cardinality(V) + 1, parents |-> P, signer |-> s, kind |-> kind,
               target |-> t, keep |-> keep]
        v == [id |-> v0.id, parents |-> P, signer |-> s, kind |-> kind, target |-> t,
              keep |-> keep, path |-> {v0.id} \cup UNION {Path(p) : p \in P},
              st |-> IF kind = "merge" THEN st ELSE Apply(st, v0)]
    IN /\ ~\E w \in V : w.parents = P /\ w.signer = s /\ w.kind = kind
                         /\ w.target = t /\ w.keep = keep
       /\ V' = V \cup {v}

Next ==
    /\ Cardinality(V) < MaxVersions
    /\ \/ \E p \in Ids :
           LET st == State(p) IN
           \E s \in st.mem :
              \/ \E t \in Addable \ st.mem : Add(st, s, {p}, "add", t, {})
              \/ \E t \in st.mem \ {s} :
                    \E keep \in SUBSET {d \in st.mem : t \in st.by[d]} :
                        Add(st, s, {p}, "remove", t, keep)
       \/ /\ Merges
          /\ \E P \in SUBSET Ids :
               /\ Cardinality(P) \in {2, 3} /\ Antichain(P)
               \* Who signs a merge does not change what it computes, so two
               \* members stand for all: two merges of the same heads are two
               \* versions, and merging them has two latest common ancestors.
               /\ LET st == MergeState(P) IN
                  st.mem # {} /\ \E s \in {"m1", "m2"} : Add(st, s, P, "merge", "none", {})

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Properties of the merge of all current heads, judged against intent.

Applies == Cardinality(Heads) >= 2 /\ (Rule = "two_heads" => Cardinality(Heads) = 2)

\* Everything the properties look at, computed once per state: the base and
\* the branch versions of the merge of all heads, the members it gives, and
\* who had authority to sign each version (a member at its fork point).
Ctx ==
    LET G == (UNION {Path(p) : p \in Heads}) \ {0}
    IN [G |-> G, B0 |-> BaseOf(Heads).mem, D0 |-> DOf(Heads), CA0 |-> CA(Heads),
        M |-> MergeState(Heads).mem,
        auth |-> [u \in G |-> ForkMembers(G, u)]]

\* The device a removal targets was added again after it, with authority.
ReAdded(c, w) == \E a \in AddsIn(c.G) : Ver(a).target = Ver(w).target /\ Before(w, a)
                                         /\ Ver(a).signer \in c.auth[a]

\* A removal signed by a device that follows the rules and had the authority
\* holds.
StolenStaysOutC(c) ==
    \A w \in RemovalsIn(c.G) :
        Ver(w).signer \in Honest \cap c.auth[w] /\ ~ReAdded(c, w) => Ver(w).target \notin c.M

\* The same, for such a signer that no version removes: voiding a branch
\* above its removal cannot bring the removed device back.
NoRevivalC(c) ==
    \A w \in RemovalsIn(c.G) :
        (Ver(w).signer \in Honest \cap c.auth[w] /\ Ver(w).signer \notin Removes(c.G)
         /\ ~ReAdded(c, w))
            => Ver(w).target \notin c.M

\* Every removal signed with authority holds, whoever signed it.
RemovalsStickC(c) ==
    \A w \in RemovalsIn(c.G) :
        Ver(w).signer \in c.auth[w] /\ ~ReAdded(c, w) => Ver(w).target \notin c.M

\* A device that follows the rules leaves only through a removal signed with
\* authority.
OnlyTrustedRemoveC(c) ==
    \A d \in Honest \cap (c.B0 \cup Adds(c.D0)) :
        d \notin c.M =>
            \E w \in RemovalsIn((c.D0 \cup c.CA0) \ {0}) :
                Ver(w).target = d /\ (w \in c.D0 => Ver(w).signer \in c.auth[w])

\* A device outside the genesis set is a member after the merge only through
\* an addition that no removal of its signer, signed with authority by a
\* device that follows the rules, is concurrent with. Judged over the whole
\* merged history: a removal in the common history can be void in the merge
\* (its signer was added on a branch), so the base's members do not vouch.
NoAddByRemovedC(c) ==
    \A d \in c.M \ Genesis :
        \E a \in AddsIn(c.G) :
            /\ Ver(a).target = d
            /\ \A w \in RemovalsIn(c.G) :
                   (Ver(w).target = Ver(a).signer /\ Ver(w).signer \in Honest \cap c.auth[w])
                       => a \in Path(w)

\* An addition signed with authority stands when its signer stays (where a
\* removal takes the devices it did not keep with it), every
\* removal of its signer signed with authority had seen it and kept the
\* device, and no removal signed with authority, other than one the addition
\* came after, removed the device: a concurrent branch does not undo what
\* one branch decided. All these judged over the whole merged history.
SeenAddStandsC(c) ==
    \A a \in AddsIn(c.G) :
        (/\ Ver(a).signer \in c.auth[a] /\ (Cascade => Ver(a).signer \in c.M)
         /\ \A w \in RemovalsIn(c.G) :
                (Ver(w).target = Ver(a).signer /\ Ver(w).signer \in c.auth[w])
                    => (a \in Path(w) /\ (Cascade => Ver(a).target \in Ver(w).keep))
         /\ ~\E w \in RemovalsIn(c.G) :
                Ver(w).target = Ver(a).target /\ Ver(w).signer \in c.auth[w] /\ ~Before(w, a))
            => Ver(a).target \in c.M

StolenStaysOut == Applies => StolenStaysOutC(Ctx)
NoRevival == Applies => NoRevivalC(Ctx)
RemovalsStick == Applies => RemovalsStickC(Ctx)
OnlyTrustedRemove == Applies => OnlyTrustedRemoveC(Ctx)
NoAddByRemoved == Applies => NoAddByRemovedC(Ctx)
SeenAddStands == Applies => SeenAddStandsC(Ctx)

\* A device every addition of which was followed by a removal of its adder,
\* signed by a device that follows the rules and not keeping it, is not a
\* member: a stolen device's puppet does not outlive the stolen device.
\* Judged on every graph, merged or not.
PuppetGone ==
    \A d \in Final.mem \ Genesis :
        \E a \in AddsIn(Ids \ {0}) :
            /\ Ver(a).target = d
            /\ ~\E w \in RemovalsIn(Ids \ {0}) :
                   /\ Ver(w).target = Ver(a).signer /\ Ver(w).signer \in Honest
                   /\ a \in Path(w) /\ d \notin Ver(w).keep

\* Merge versions change nothing: merging the latest changes directly gives
\* the same members as merging through the merge versions members signed on
\* the way, in whatever order they merged.
Tips == {i \in Ids : (i = 0 \/ Ver(i).kind # "merge")
                     /\ ~\E v \in V : v.kind # "merge" /\ Before(i, v.id)}
Direct == IF Cardinality(Tips) = 1 THEN State(CHOOSE t \in Tips : TRUE) ELSE MergeState(Tips)
MergeNeutral == Final.mem = Direct.mem

\* All properties at once, sharing one computation of the merge.
AllProperties ==
    /\ Applies =>
         LET c == Ctx IN
         /\ StolenStaysOutC(c) /\ NoRevivalC(c) /\ RemovalsStickC(c)
         /\ OnlyTrustedRemoveC(c) /\ NoAddByRemovedC(c) /\ SeenAddStandsC(c)
    /\ PuppetGone
    /\ MergeNeutral

\* With epoch numbers, two branches that both remove make two keys under one
\* number. Naming by version hash cannot, by construction.
EpochNum(i) == Cardinality(RemovalsIn(Path(i) \ {0}))
EpochMaker(i) ==
    LET R == RemovalsIn(Path(i) \ {0})
    IN IF R = {} THEN 0 ELSE CHOOSE j \in R : \A k \in R : k <= j
NoSilentEpochDrop ==
    Applies =>
        \A h1, h2 \in Heads :
            \/ h1 = h2 \/ EpochNames = "version"
            \/ EpochNum(h1) # EpochNum(h2) \/ EpochMaker(h1) = EpochMaker(h2)

\* Witnesses, each expected to fail: the passing runs reach a merge of three
\* heads, a merge version, and a merge with several latest common ancestors.
NeverThreeHeads == Cardinality(Heads) < 3
NeverMergeVersion == ~\E v \in V : v.kind = "merge"
NeverCrissCross == ~(Applies /\ Cardinality(MCA(Heads)) >= 2)
=============================================================================
