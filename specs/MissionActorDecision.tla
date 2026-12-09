------------------------- MODULE MissionActorDecision -------------------------
(*
 * The Decision: one record for anything that needs an answer.
 *
 * A mission's step asks a Decision. Its handler stages run in order: rules,
 * program, manager, person. Rules answer at once or pass. The program and the
 * manager answer later (the program through a step, the manager through a model
 * call whose answer arrives as an entry), and either may arrive after its stage
 * has timed out and the Decision has moved on. The person can answer from two
 * surfaces at once (a phone and a terminal). A deadline can fire at any moment
 * and answers with the Decision's safe default. The asking mission can end at
 * any moment, which withdraws its open Decisions.
 *
 * Every answer is a conditional write: it applies only while the Decision is
 * open and at the answering stage. The answer, the asker's `decision.answered`
 * or `decision.expired` entry, and a consequence the kernel owns are written in
 * one transaction.
 *
 * Choices: "wait" (safe, the deadline default), "go" (any stage), and "spend"
 * (only the person may choose it).
 *
 * `Flaw` selects a liar configuration:
 *   "none"            the design as modelled
 *   "no_check"        an answer is written without checking that the Decision
 *                     is open
 *   "late_stage"      an answer from a stage that has timed out is accepted
 *   "no_withdraw"     the asker ends and its open Decisions stay open
 *   "rule_spends"     a rule may choose a person-only choice
 *   "deadline_no_check" the deadline fires without checking that the Decision
 *                     is open
 *)

EXTENDS Integers, Sequences, FiniteSets

CONSTANTS Flaw

Stages == <<"rules", "program", "manager", "person">>
NStages == 4
Choices == {"wait", "go", "spend"}
Safe == {"wait"}
PersonOnly == {"spend"}
None == "none"

VARIABLES
    asked,      \* the Decision exists
    dstate,     \* "open", "answered", "expired", "withdrawn"
    stage,      \* index into Stages of the current stage
    answers,    \* sequence of answers written: [choice, stage]
    inflight,   \* answers on their way from async stages: <<stageIndex, choice>>
    applied,    \* times the consequence was carried out
    told,       \* entries delivered to the asking mission
    asker       \* "active" or "ended"

vars == <<asked, dstate, stage, answers, inflight, applied, told, asker>>

Init ==
    /\ asked = FALSE /\ dstate = "open" /\ stage = 1 /\ answers = <<>>
    /\ inflight = {} /\ applied = 0 /\ told = 0 /\ asker = "active"

Ask ==
    /\ ~asked /\ asker = "active"
    /\ asked' = TRUE
    /\ UNCHANGED <<dstate, stage, answers, inflight, applied, told, asker>>

\* The conditional write of an answer from stage i.
CanWrite(i) ==
    /\ asked
    /\ Flaw = "no_check" \/ dstate = "open"
    /\ Flaw = "late_stage" \/ stage = i

WriteAnswer(i, c) ==
    /\ dstate' = "answered"
    /\ answers' = Append(answers, [choice |-> c, stage |-> Stages[i]])
    /\ applied' = applied + 1
    /\ told' = IF asker = "active" THEN told + 1 ELSE told

\* Rules answer at once with a choice that is not person-only, or pass.
RulesAnswer(c) ==
    /\ asked /\ dstate = "open" /\ stage = 1
    /\ c \notin PersonOnly \/ Flaw = "rule_spends"
    /\ CanWrite(1)
    /\ WriteAnswer(1, c)
    /\ UNCHANGED <<asked, stage, inflight, asker>>

Pass ==
    /\ asked /\ dstate = "open" /\ stage < NStages
    /\ stage' = stage + 1
    /\ UNCHANGED <<asked, dstate, answers, inflight, applied, told, asker>>

\* The program, the manager, or the person (from either surface) sends an
\* answer, which arrives later.
Send(i, c) ==
    /\ asked /\ dstate = "open" /\ stage = i /\ i \in 2..NStages
    /\ i < NStages => c \notin PersonOnly
    /\ Cardinality(inflight) < 3
    /\ <<i, c>> \notin inflight
    /\ inflight' = inflight \cup {<<i, c>>}
    /\ UNCHANGED <<asked, dstate, stage, answers, applied, told, asker>>

\* An answer arrives. It is written only if the write's condition holds;
\* otherwise it is refused and changes nothing.
Arrive(m) ==
    /\ m \in inflight
    /\ inflight' = inflight \ {m}
    /\ IF CanWrite(m[1])
       THEN WriteAnswer(m[1], m[2])
       ELSE UNCHANGED <<dstate, answers, applied, told>>
    /\ UNCHANGED <<asked, stage, asker>>

\* The deadline answers with the safe default, or, for a Decision with no
\* default, expires it.
Deadline(default) ==
    /\ asked
    /\ Flaw \in {"no_check", "deadline_no_check"} \/ dstate = "open"
    /\ IF default
       THEN /\ dstate' = "answered"
            /\ answers' = Append(answers, [choice |-> "wait", stage |-> "deadline"])
            /\ applied' = applied + 1
       ELSE /\ dstate' = "expired"
            /\ UNCHANGED <<answers, applied>>
    /\ told' = IF asker = "active" THEN told + 1 ELSE told
    /\ UNCHANGED <<asked, stage, inflight, asker>>

\* The asking mission ends; in the same transaction its open Decisions are
\* withdrawn.
AskerEnds ==
    /\ asker = "active"
    /\ asker' = "ended"
    /\ IF asked /\ dstate = "open" /\ Flaw # "no_withdraw"
       THEN dstate' = "withdrawn"
       ELSE UNCHANGED dstate
    /\ UNCHANGED <<asked, stage, answers, inflight, applied, told>>

Next ==
    \/ Ask \/ Pass \/ AskerEnds
    \/ \E b \in BOOLEAN : Deadline(b)
    \/ \E c \in Choices : RulesAnswer(c)
    \/ \E i \in 2..NStages, c \in Choices : Send(i, c)
    \/ \E m \in inflight : Arrive(m)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ dstate \in {"open", "answered", "expired", "withdrawn"}
    /\ stage \in 1..NStages
    /\ asker \in {"active", "ended"}

\* A Decision is answered at most once, and its consequence carried out once.
AnsweredOnce ==
    /\ Len(answers) <= 1
    /\ applied <= 1
    /\ (dstate = "answered") => (Len(answers) = 1)

\* An answer comes from the stage the Decision was at when it was written,
\* never from a stage it had already left.
StageOrder ==
    \A j \in 1..Len(answers) :
        answers[j].stage = "deadline" \/ answers[j].stage = Stages[stage]

\* Only the person chooses a person-only choice; the deadline only a safe one.
PersonOnlyChoices ==
    \A j \in 1..Len(answers) :
        /\ answers[j].choice \in PersonOnly => answers[j].stage = "person"
        /\ answers[j].stage = "deadline" => answers[j].choice \in Safe

\* A withdrawn Decision never takes an answer, and an answer never applies
\* for a mission that has ended.
WithdrawnNeverApplies ==
    /\ dstate = "withdrawn" => applied = 0
    /\ applied <= told

\* The asker hears exactly one outcome, only while it is running.
AskerToldOnce ==
    /\ told <= 1
    /\ told = 1 => dstate \in {"answered", "expired"}
=============================================================================
