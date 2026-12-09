------------------------ MODULE MissionActorDefinition ------------------------
(*
 * Definitions, pinning, and self-change of the mission actor.
 *
 * Mission M1 is a child of the root and mission M2 a child of M1; G is the
 * global definition. Each owner has a head (its newest version) and a history;
 * a running mission is pinned to one version. A definition is modelled by the
 * two parts that carry authority: its grants (a set) and its evolve setting.
 * A mission holds the grants of its pinned version met with its parent's: the
 * root holds every grant.
 *
 * Who changes what:
 *   - The person writes a version for any owner, with or without moving the
 *     pin, and answers Decisions.
 *   - An agent of a mission changes its own mission's definition. Under `self`
 *     a change that passes the checks is written and the pin moves at the next
 *     step boundary; under `ask`, or when a check fails, the change becomes a
 *     Decision for the person. The checks: the new grants are contained in the
 *     grants the mission holds now, the evolve setting is unchanged, and the
 *     owner is the agent's own mission. A revert by an agent is a change like
 *     any other.
 *   - A Decision records the grants it would add; when the person answers
 *     `apply`, the change is checked again against the mission's pinned version,
 *     and it is refused if it would add grants the Decision did not list.
 *   - The pin moves only between steps.
 *
 * `Flaw` selects a liar configuration:
 *   "none"               the design as modelled
 *   "check_head"         the grant check compares with the head, which the
 *                        person may have written wider without moving the pin
 *   "stale_apply"        `apply` writes the Decision's version without checking
 *                        it again, after the person narrowed the mission
 *   "revert_unchecked"   an agent's revert skips the checks
 *   "no_owner_check"     an agent may change its parent's definition
 *   "stored_child"       a child mission's grants are stored when it starts,
 *                        not met with its parent's
 *   "mid_step_move"      the pin may move while a step is running
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    Grants,      \* e.g. {"read", "start"}
    MaxActs,     \* Bound on changes made, for finite checking
    Flaw

Missions == {"M1", "M2"}
Owners == Missions \cup {"G"}
ParentOf == [m \in Missions |-> IF m = "M2" THEN "M1" ELSE "root"]
Bodies == [grants : SUBSET Grants, evolve : {"self", "ask"}]
NoBody == [grants |-> {}, evolve |-> "none"]

VARIABLES
    head,       \* [Owners -> Bodies]
    history,    \* [Owners -> SUBSET Bodies]
    pin,        \* [Missions -> Bodies]
    moving,     \* [Missions -> Bodies \cup {NoBody}]: a pin move queued for the boundary
    mover,      \* [Missions -> {"person", "agent"}]: who queued that move
    stored,     \* M2's grants as stored when it started (liar "stored_child" only)
    asks,       \* open Decisions: set of [m, body, adds]
    stepping,   \* [Missions -> Bodies \cup {NoBody}]: the version a running step uses
    bad,        \* ghost: rules an agent broke, as <<kind, mission>>
    stepsOff,   \* ghost: steps that committed under a version other than the pin
    acts

vars == <<head, history, pin, moving, mover, stored, asks, stepping, bad, stepsOff, acts>>

Init ==
    /\ \E b1, b2 \in Bodies :
        /\ b1.grants = Grants /\ b2.grants \subseteq b1.grants
        /\ head = [o \in Owners |-> IF o = "M2" THEN b2 ELSE b1]
        /\ history = [o \in Owners |-> {head[o]}]
        /\ pin = [m \in Missions |-> head[m]]
    /\ moving = [m \in Missions |-> NoBody]
    /\ mover = [m \in Missions |-> "person"]
    /\ stored = pin["M2"].grants
    /\ asks = {}
    /\ stepping = [m \in Missions |-> NoBody]
    /\ bad = {} /\ stepsOff = 0 /\ acts = 0

HeldM1(p) == p["M1"].grants
HeldM2(p, st) == IF Flaw = "stored_child" THEN st ELSE p["M2"].grants \cap HeldM1(p)
Held(p, st, m) == IF m = "M1" THEN HeldM1(p) ELSE HeldM2(p, st)

\* An agent of mission m proposes a body for owner `target`.
AgentChange(m, target, body) ==
    /\ acts < MaxActs /\ stepping[m] = NoBody
    /\ target \in Owners
    /\ LET base == IF Flaw = "check_head" THEN head[m].grants ELSE Held(pin, stored, m)
           ownOK == target = m \/ (Flaw = "no_owner_check" /\ target \in Missions)
           passes == /\ ownOK
                     /\ body.grants \subseteq base
                     /\ body.evolve = pin[m].evolve
           applies == passes /\ pin[m].evolve = "self"
       IN IF applies
          THEN /\ head' = [head EXCEPT ![target] = body]
               /\ history' = [history EXCEPT ![target] = @ \cup {body}]
               /\ IF target \in Missions
                  THEN /\ moving' = [moving EXCEPT ![target] = body]
                       /\ mover' = [mover EXCEPT ![target] = "agent"]
                  ELSE UNCHANGED <<moving, mover>>
               /\ bad' = IF target # m THEN bad \cup {<<"other", m>>} ELSE bad
               /\ UNCHANGED asks
          ELSE /\ target = m
               /\ asks' = asks \cup {[m |-> m, body |-> body,
                                      adds |-> body.grants \ Held(pin, stored, m)]}
               /\ UNCHANGED <<head, history, moving, mover, bad>>
    /\ acts' = acts + 1
    /\ UNCHANGED <<pin, stored, stepping, stepsOff>>

\* An agent of m reverts to an earlier version of its own definition.
AgentRevert(m, body) ==
    /\ acts < MaxActs /\ stepping[m] = NoBody
    /\ body \in history[m] /\ body # head[m]
    /\ pin[m].evolve = "self"
    /\ \/ Flaw = "revert_unchecked"
       \/ body.grants \subseteq Held(pin, stored, m) /\ body.evolve = pin[m].evolve
    /\ head' = [head EXCEPT ![m] = body]
    /\ moving' = [moving EXCEPT ![m] = body]
    /\ mover' = [mover EXCEPT ![m] = "agent"]
    /\ acts' = acts + 1
    /\ UNCHANGED <<history, pin, stored, asks, stepping, bad, stepsOff>>

\* The person writes a version for any owner, moving the pin or not.
PersonWrite(o, body, move) ==
    /\ acts < MaxActs
    /\ head' = [head EXCEPT ![o] = body]
    /\ history' = [history EXCEPT ![o] = @ \cup {body}]
    /\ moving' = IF move /\ o \in Missions THEN [moving EXCEPT ![o] = body] ELSE moving
    /\ mover' = IF move /\ o \in Missions THEN [mover EXCEPT ![o] = "person"] ELSE mover
    /\ acts' = acts + 1
    /\ UNCHANGED <<pin, stored, asks, stepping, bad, stepsOff>>

\* The person answers a Decision. `apply` is checked again: it may add only the
\* grants the Decision listed.
PersonAnswer(d, apply) ==
    /\ d \in asks
    /\ asks' = asks \ {d}
    /\ IF apply /\ (Flaw = "stale_apply"
                    \/ d.body.grants \ Held(pin, stored, d.m) \subseteq d.adds)
       THEN /\ head' = [head EXCEPT ![d.m] = d.body]
            /\ history' = [history EXCEPT ![d.m] = @ \cup {d.body}]
            /\ moving' = [moving EXCEPT ![d.m] = d.body]
            /\ mover' = [mover EXCEPT ![d.m] = "person"]
            /\ bad' = IF d.body.grants \ Held(pin, stored, d.m) \subseteq d.adds
                      THEN bad ELSE bad \cup {<<"unlisted", d.m>>}
       ELSE UNCHANGED <<head, history, moving, mover, bad>>
    /\ UNCHANGED <<pin, stored, stepping, stepsOff, acts>>

\* A step starts under the pin and commits later.
StepStart(m) ==
    /\ stepping[m] = NoBody
    /\ stepping' = [stepping EXCEPT ![m] = pin[m]]
    /\ UNCHANGED <<head, history, pin, moving, mover, stored, asks, bad, stepsOff, acts>>

StepCommit(m) ==
    /\ stepping[m] # NoBody
    /\ stepsOff' = IF stepping[m] # pin[m] THEN stepsOff + 1 ELSE stepsOff
    /\ stepping' = [stepping EXCEPT ![m] = NoBody]
    /\ UNCHANGED <<head, history, pin, moving, mover, stored, asks, bad, acts>>

\* The queued move takes effect between steps.
Boundary(m) ==
    /\ moving[m] # NoBody
    /\ Flaw = "mid_step_move" \/ stepping[m] = NoBody
    /\ pin' = [pin EXCEPT ![m] = moving[m]]
    /\ moving' = [moving EXCEPT ![m] = NoBody]
    \* An agent's move never adds a grant any mission holds, nor changes evolve.
    /\ bad' = IF mover[m] = "agent"
              THEN bad \cup {<<"widen", x>> : x \in {y \in Missions :
                               ~(Held(pin', stored, y) \subseteq Held(pin, stored, y))}}
                       \cup (IF moving[m].evolve # pin[m].evolve THEN {<<"evolve", m>>} ELSE {})
              ELSE bad
    /\ UNCHANGED <<head, history, mover, stored, asks, stepping, stepsOff, acts>>

Next ==
    \/ \E m \in Missions, o \in Owners, b \in Bodies : AgentChange(m, o, b)
    \/ \E m \in Missions, b \in Bodies : AgentRevert(m, b)
    \/ \E o \in Owners, b \in Bodies, mv \in BOOLEAN : PersonWrite(o, b, mv)
    \/ \E d \in asks, a \in BOOLEAN : PersonAnswer(d, a)
    \/ \E m \in Missions : StepStart(m) \/ StepCommit(m) \/ Boundary(m)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ head \in [Owners -> Bodies]
    /\ pin \in [Missions -> Bodies]

\* The grants a mission holds never grow, and its evolve setting never
\* changes, by an agent's act: only by the person's write or answer. No agent
\* changes another mission or the global definition, and no answer applies
\* grants its Decision did not list.
SelfChangeNarrows ==
    bad = {}

\* A child mission's grants are always contained in its parent's.
ChildWithinParent ==
    HeldM2(pin, stored) \subseteq HeldM1(pin)

\* Every step commits under the version it started with, which is the pin.
StepUnderPin ==
    stepsOff = 0
=============================================================================
