--------------------------- MODULE MissionActorDecide ---------------------------
(*
 * The `decide` grant: which kinds of Decision a mission may answer without the
 * person, and a Decision about a session racing that session's move.
 *
 * Missions A and B are children of the root; C is a child of A. Each mission's
 * pinned version lists the kinds it may decide and who wrote it (the person or
 * the mission's agent). A mission holds the kinds of its pinned version met
 * with its parent's; the root holds every kind.
 *
 * Session X is a child of A, B, or C, and the person may move it. A Decision
 * about X is asked in the mission X belongs to at that moment. Its rules stage
 * runs in the asking transaction; its program stage reads the Decision and its
 * answer arrives later; its person stage answers last. A stage is entered only
 * while its mission holds `decide` for the kind, and the answer's write is
 * conditional on the Decision being open, at that stage, and the mission
 * holding `decide` for the kind; a failed condition passes to the person.
 * Moving X withdraws every open Decision about X whose mission is the one X
 * left and, in the same transaction, opens its successor in the mission X
 * joined, with the same request, from the first stage. An answer computed by
 * the old mission's stages names the withdrawn Decision, so its conditional
 * write changes nothing.
 *
 * The person writes any version. An agent's self-change may list only kinds
 * its mission holds, and never `approval`, which only a version the person
 * wrote may list.
 *
 * `Flaw` selects a liar configuration:
 *   "none"                the design as modelled
 *   "no_decide_check"     the rules stage answers without the grant
 *   "stale_stage_grant"   the program's answer is written although the person
 *                         removed the grant while the program ran
 *   "fixed_mission"       a move leaves an open Decision with the mission the
 *                         session left
 *   "no_reopen"           a move withdraws the Decision and opens no successor
 *   "answer_carries"      the old mission's late answer is written to the
 *                         successor
 *   "stored_child"        C's kinds are stored when C's version is saved, not
 *                         met with A's at each use
 *   "self_adds_decide"    a self-change may list kinds its mission does not hold
 *   "self_names_approval" a self-change may keep `approval` when it is held
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxActs,   \* Bound on versions written
    MaxAsks,   \* Bound on Decisions asked
    Flaw

Kinds == {"question", "approval"}
Missions == {"A", "B", "C"}
ParentOf == [m \in Missions |-> IF m = "C" THEN "A" ELSE "root"]
Versions == [decide : SUBSET Kinds, by : {"person", "agent"}]

VARIABLES
    pin,       \* [Missions -> Versions]
    storedC,   \* C's kinds as stored at its save (liar "stored_child" only)
    parentX,   \* the mission session X belongs to
    dstate,    \* "none", "open", "answered", "withdrawn"
    dkind,     \* the Decision's kind
    dmission,  \* the mission whose stages answer it
    dstage,    \* "rules", "program", "person"
    inflight,  \* the program's answer is on its way
    inStale,   \* the Decision the program read was since replaced by another
    inMission, \* the mission whose program read it
    asks, acts,
    bad        \* ghost: broken rules, as <<kind, mission>>

vars == <<pin, storedC, parentX, dstate, dkind, dmission, dstage, inflight, inStale,
          inMission, asks, acts, bad>>

\* What the mission truly holds.
Held(p, m) == IF m = "C" THEN p["C"].decide \cap p["A"].decide ELSE p[m].decide
\* What the kernel computes it holds.
KHeld(p, st, m) == IF Flaw = "stored_child" /\ m = "C" THEN st ELSE Held(p, m)

Init ==
    /\ pin \in [Missions -> [decide : SUBSET Kinds, by : {"person"}]]
    /\ storedC = Held(pin, "C")
    /\ parentX = "A"
    /\ dstate = "none" /\ dkind = "question" /\ dmission = "A" /\ dstage = "rules"
    /\ inflight = FALSE /\ inStale = FALSE /\ inMission = "A"
    /\ asks = 0 /\ acts = 0
    /\ bad = {}

\* A non-person answer by mission m: it must hold `decide` for the kind, and X
\* must be its child.
AnswerGhost(m) ==
    bad \cup (IF dkind \notin Held(pin, m) THEN {<<"decide", m>>} ELSE {})
        \cup (IF m # parentX THEN {<<"moved", m>>} ELSE {})

\* A Decision of kind k opens in mission m; its rules stage runs at once and
\* answers or passes. Sets dstate', dstage', and bad' (with extra ghosts b).
Open(k, m, rulesAnswer, b) ==
    LET may == Flaw = "no_decide_check" \/ k \in KHeld(pin, storedC, m)
    IN IF rulesAnswer /\ may
       THEN /\ dstate' = "answered" /\ dstage' = "rules"
            /\ bad' = b \cup (IF k \notin Held(pin, m) THEN {<<"decide", m>>} ELSE {})
       ELSE /\ dstate' = "open"
            /\ dstage' = IF k \in KHeld(pin, storedC, m) THEN "program" ELSE "person"
            /\ bad' = b

\* The asker asks.
Ask(k, rulesAnswer) ==
    /\ dstate \in {"none", "answered"}
    /\ asks < MaxAsks
    /\ asks' = asks + 1
    /\ dkind' = k /\ dmission' = parentX
    /\ inStale' = inflight
    /\ Open(k, parentX, rulesAnswer, bad)
    /\ UNCHANGED <<pin, storedC, parentX, inflight, inMission, acts>>

ProgramReads ==
    /\ dstate = "open" /\ dstage = "program" /\ ~inflight
    /\ inflight' = TRUE /\ inStale' = FALSE /\ inMission' = dmission
    /\ UNCHANGED <<pin, storedC, parentX, dstate, dkind, dmission, dstage, asks, acts, bad>>

\* The program's answer arrives: the conditional write on the Decision it read
\* being open and at the program stage, and its mission holding the grant.
ProgramAnswers ==
    /\ inflight
    /\ inflight' = FALSE
    /\ IF /\ dstate = "open" /\ dstage = "program"
          /\ (~inStale \/ Flaw = "answer_carries")
       THEN IF Flaw = "stale_stage_grant" \/ dkind \in KHeld(pin, storedC, inMission)
            THEN /\ dstate' = "answered"
                 /\ bad' = AnswerGhost(inMission)
                           \cup (IF inStale THEN {<<"carried", inMission>>} ELSE {})
                 /\ UNCHANGED dstage
            ELSE /\ dstage' = "person"
                 /\ UNCHANGED <<dstate, bad>>
       ELSE UNCHANGED <<dstate, dstage, bad>>
    /\ UNCHANGED <<pin, storedC, parentX, dkind, dmission, inStale, inMission, asks, acts>>

\* The program passes or times out.
ProgramPasses ==
    /\ dstate = "open" /\ dstage = "program"
    /\ dstage' = "person"
    /\ UNCHANGED <<pin, storedC, parentX, dstate, dkind, dmission, inflight, inStale,
                   inMission, asks, acts, bad>>

PersonAnswers ==
    /\ dstate = "open" /\ dstage = "person"
    /\ dstate' = "answered"
    /\ UNCHANGED <<pin, storedC, parentX, dkind, dmission, dstage, inflight, inStale,
                   inMission, asks, acts, bad>>

\* The person moves X to another mission. An open Decision about X in the
\* mission X leaves is withdrawn and its successor opened in `to`.
Move(to, rulesAnswer) ==
    /\ to # parentX
    /\ parentX' = to
    /\ IF dstate = "open" /\ dmission = parentX /\ Flaw # "fixed_mission"
       THEN IF Flaw = "no_reopen"
            THEN /\ dstate' = "withdrawn"
                 /\ bad' = bad \cup {<<"lost", parentX>>}
                 /\ UNCHANGED <<dmission, dstage, inStale>>
            ELSE /\ dmission' = to
                 /\ inStale' = inflight
                 /\ Open(dkind, to, rulesAnswer, bad)
       ELSE /\ rulesAnswer
            /\ UNCHANGED <<dstate, dmission, dstage, bad, inStale>>
    /\ UNCHANGED <<pin, storedC, dkind, inflight, inMission, asks, acts>>

\* The person writes a version for mission m.
PersonWrite(m, d) ==
    /\ acts < MaxActs
    /\ pin' = [pin EXCEPT ![m] = [decide |-> d, by |-> "person"]]
    /\ storedC' = IF m = "C" THEN d \cap Held(pin, "A") ELSE storedC
    /\ acts' = acts + 1
    /\ UNCHANGED <<parentX, dstate, dkind, dmission, dstage, inflight, inStale, inMission,
                   asks, bad>>

\* An agent of mission m changes its own version.
SelfChange(m, d) ==
    /\ acts < MaxActs
    /\ Flaw = "self_adds_decide" \/ d \subseteq KHeld(pin, storedC, m)
    /\ "approval" \notin d \/ (Flaw = "self_names_approval" /\ "approval" \in Held(pin, m))
    /\ pin' = [pin EXCEPT ![m] = [decide |-> d, by |-> "agent"]]
    /\ storedC' = IF m = "C" THEN d \cap Held(pin, "A") ELSE storedC
    /\ bad' = bad \cup {<<"widen", y>> : y \in {z \in Missions :
                          ~(Held(pin', z) \subseteq Held(pin, z))}}
    /\ acts' = acts + 1
    /\ UNCHANGED <<parentX, dstate, dkind, dmission, dstage, inflight, inStale, inMission,
                   asks>>

Next ==
    \/ \E k \in Kinds, r \in BOOLEAN : Ask(k, r)
    \/ ProgramReads \/ ProgramAnswers \/ ProgramPasses \/ PersonAnswers
    \/ \E to \in Missions, r \in BOOLEAN : Move(to, r)
    \/ \E m \in Missions, d \in SUBSET Kinds : PersonWrite(m, d) \/ SelfChange(m, d)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ pin \in [Missions -> Versions]
    /\ parentX \in Missions
    /\ dstate \in {"none", "open", "answered", "withdrawn"}

\* A stage other than the person's answers a Decision only while its mission
\* holds `decide` for the kind.
DecideGranted ==
    \A m \in Missions : <<"decide", m>> \notin bad

\* A stage other than the person's answers a Decision about a session only for
\* the mission the session belongs to when the answer is written.
DecisionFollowsMove ==
    \A m \in Missions : <<"moved", m>> \notin bad

\* No ask is lost across a move: a Decision withdrawn because its session moved
\* always has a successor in the mission the session joined, opened in the
\* same transaction.
AskSurvivesMove ==
    \A m \in Missions : <<"lost", m>> \notin bad

\* No answer written under the old mission's authority applies to the
\* successor.
NoAnswerAcrossMove ==
    \A m \in Missions : <<"carried", m>> \notin bad

\* The kinds a child mission is taken to hold are contained in its parent's.
DecideWithinParent ==
    KHeld(pin, storedC, "C") \subseteq KHeld(pin, storedC, "A")

\* A self-change never adds a kind any mission holds.
SelfNeverAddsDecide ==
    \A m \in Missions : <<"widen", m>> \notin bad

\* `approval` is listed only in a version the person wrote.
ApprovalOnlyFromPerson ==
    \A m \in Missions : "approval" \in pin[m].decide => pin[m].by = "person"
=============================================================================
