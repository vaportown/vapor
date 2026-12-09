--------------------------- MODULE MissionActorCommit ---------------------------
(*
 * A step's prepare and commit, with every other transaction between them.
 *
 * Missions M1 and M2 each have a revision and one pending entry about session
 * X, which starts as M1's child. A step prepares outside any transaction: it
 * reads its mission's revision and X's row (parent, generation, status, and
 * the report-owned `pid`) and computes the change its entry makes:
 *   child.lost(g)     a starting or running row of generation g becomes lost
 *   child.resumed(g)  a lost row of generation g becomes running
 * An entry about another generation, or about a session that is not the
 * mission's child, changes nothing. The commit is one transaction,
 * conditional on the mission's revision being the one the step read; it
 * writes only the columns it changes, marks the entry done, and raises the
 * revision. On a mismatch it writes nothing and the step is prepared again.
 * The daemon may crash between prepare and commit: the prepared step is lost
 * and the entry stays pending.
 *
 * Between prepare and commit:
 *   - the person moves X from M1 to M2 (raises both revisions);
 *   - the person answers the fence: X's generation rises and the row waits,
 *     fenced, until the old process is observed gone (raises the revision);
 *   - the old process is observed gone and the restart is planned (raises);
 *   - the executor starts the planned restart: running, a new generation
 *     (raises the revision);
 *   - the wrapper writes `pid`, which no step writes (raises nothing);
 *   - the other mission's step.
 *
 * `Flaw` selects a liar configuration:
 *   "none"             the design as modelled
 *   "entry_only"       the commit checks only that its entry is pending
 *   "move_no_rev"      a move does not raise the revisions
 *   "dispatch_no_rev"  the executor's start does not raise the revision
 *   "fence_no_rev"     the fence answer does not raise the revision
 *   "full_copy"        the commit writes back every column it read
 *   "entry_only_copy"  both of the last flaws of the kernel crate together:
 *                      the commit checks only its entry and writes back every
 *                      column it read
 *)

EXTENDS Integers

CONSTANT Flaw

Missions == {"M1", "M2"}
Statuses == {"starting", "running", "lost", "fenced"}

VARIABLES
    rev,       \* [Missions -> Nat]
    inM,       \* [Missions -> BOOLEAN]: X has a child row in that mission
    gen, status, pid,
    verK,      \* version of the kernel-owned columns (parent, generation, status)
    verP,      \* version of `pid`
    entry,     \* [Missions -> [kind, g, done]]
    prep,      \* [Missions -> the prepared step, or a record with ok = FALSE]
    moved, fenceGen, dispatched, crashed, reported,
    bad        \* ghost: broken rules

vars == <<rev, inM, gen, status, pid, verK, verP, entry, prep, moved, fenceGen,
          dispatched, crashed, reported, bad>>

NoPrep == [ok |-> FALSE, rev |-> 0, verK |-> 0, verP |-> 0, writes |-> {},
           status |-> "none", gen |-> 0, pid |-> 0, inM |-> FALSE]

Init ==
    /\ rev = [m \in Missions |-> 0]
    /\ inM = [m \in Missions |-> m = "M1"]
    /\ gen = 0 /\ status \in {"starting", "running", "lost"} /\ pid = 0
    /\ verK = 0 /\ verP = 0
    /\ entry \in [Missions -> [kind : {"lost", "resumed"}, g : {0}, done : {FALSE}]]
    /\ prep = [m \in Missions |-> NoPrep]
    /\ moved = FALSE /\ fenceGen = -1 /\ dispatched = FALSE /\ crashed = FALSE
    /\ reported = FALSE
    /\ bad = {}

Copy == Flaw \in {"full_copy", "entry_only_copy"}
CheckRev == Flaw \notin {"entry_only", "entry_only_copy"}

\* The step's new status, computed from what it read.
NewStatus(m, e) ==
    IF ~inM[m] \/ gen # e.g THEN status
    ELSE IF e.kind = "lost" /\ status \in {"starting", "running"} THEN "lost"
    ELSE IF e.kind = "resumed" /\ status = "lost" THEN "running"
    ELSE status

Prepare(m) ==
    /\ ~entry[m].done /\ ~prep[m].ok
    /\ LET ns == NewStatus(m, entry[m])
           w == IF Copy /\ inM[m] THEN {"status", "gen", "pid"}
                ELSE IF ns # status THEN {"status"} ELSE {}
       IN prep' = [prep EXCEPT ![m] =
                    [ok |-> TRUE, rev |-> rev[m], verK |-> verK, verP |-> verP,
                     writes |-> w, status |-> ns, gen |-> gen, pid |-> pid,
                     inM |-> inM[m]]]
    /\ UNCHANGED <<rev, inM, gen, status, pid, verK, verP, entry, moved, fenceGen,
                   dispatched, crashed, reported, bad>>

\* The commit: one transaction, conditional on the revision.
Commit(m) ==
    /\ prep[m].ok
    /\ LET p == prep[m] IN
       IF CheckRev /\ rev[m] # p.rev
       THEN \* Nothing is written; the step is prepared again.
            /\ prep' = [prep EXCEPT ![m] = NoPrep]
            /\ UNCHANGED <<rev, inM, gen, status, pid, verK, verP, entry, bad>>
       ELSE /\ rev' = [rev EXCEPT ![m] = @ + 1]
            /\ entry' = [entry EXCEPT ![m].done = TRUE]
            /\ prep' = [prep EXCEPT ![m] = NoPrep]
            /\ IF p.writes = {}
               THEN UNCHANGED <<inM, gen, status, pid, verK, verP, bad>>
               ELSE \* The child row is written under this mission.
                    /\ inM' = [inM EXCEPT ![m] = TRUE]
                    /\ status' = p.status
                    /\ gen' = IF "gen" \in p.writes THEN p.gen ELSE gen
                    /\ pid' = IF "pid" \in p.writes THEN p.pid ELSE pid
                    /\ verK' = verK + 1
                    /\ verP' = IF "pid" \in p.writes THEN verP + 1 ELSE verP
                    /\ bad' = bad
                         \cup (IF verK # p.verK \/ ("pid" \in p.writes /\ verP # p.verP)
                               THEN {"stale"} ELSE {})
                         \cup (IF gen' < gen THEN {"gen_down"} ELSE {})
    /\ UNCHANGED <<moved, fenceGen, dispatched, crashed, reported>>

Crash(m) ==
    /\ prep[m].ok /\ ~crashed
    /\ crashed' = TRUE
    /\ prep' = [prep EXCEPT ![m] = NoPrep]
    /\ UNCHANGED <<rev, inM, gen, status, pid, verK, verP, entry, moved, fenceGen,
                   dispatched, reported, bad>>

Raise(m, f) == IF Flaw = f THEN rev ELSE [rev EXCEPT ![m] = @ + 1]
Owner == IF inM["M1"] THEN "M1" ELSE "M2"

\* The person moves X from M1 to M2; the parent check is the expected source.
Move ==
    /\ ~moved /\ inM["M1"] /\ ~inM["M2"]
    /\ moved' = TRUE
    /\ inM' = [inM EXCEPT !["M1"] = FALSE, !["M2"] = TRUE]
    /\ verK' = verK + 1
    /\ rev' = IF Flaw = "move_no_rev" THEN rev ELSE [m \in Missions |-> rev[m] + 1]
    /\ UNCHANGED <<gen, status, pid, verP, entry, prep, fenceGen, dispatched, crashed,
                   reported, bad>>

\* The person answers the fence for a lost X: the generation rises and the row
\* waits for the old process to be observed gone.
FenceAnswer ==
    /\ fenceGen < 0 /\ status = "lost"
    /\ gen' = gen + 1 /\ fenceGen' = gen + 1
    /\ status' = "fenced"
    /\ verK' = verK + 1
    /\ rev' = Raise(Owner, "fence_no_rev")
    /\ UNCHANGED <<inM, pid, verP, entry, prep, moved, dispatched, crashed, reported, bad>>

\* The old process is observed gone: the restart is planned.
ObservedGone ==
    /\ status = "fenced"
    /\ status' = "starting"
    /\ verK' = verK + 1
    /\ rev' = [rev EXCEPT ![Owner] = @ + 1]
    /\ UNCHANGED <<inM, gen, pid, verP, entry, prep, moved, fenceGen, dispatched, crashed,
                   reported, bad>>

\* The executor starts the planned launch: running, a new generation.
Dispatch ==
    /\ ~dispatched /\ status = "starting"
    /\ dispatched' = TRUE
    /\ status' = "running" /\ gen' = gen + 1
    /\ verK' = verK + 1
    /\ rev' = Raise(Owner, "dispatch_no_rev")
    /\ UNCHANGED <<inM, pid, verP, entry, prep, moved, fenceGen, crashed, reported, bad>>

\* The wrapper writes its report-owned `pid`; this raises no revision.
Report ==
    /\ ~reported
    /\ reported' = TRUE
    /\ pid' = pid + 1 /\ verP' = verP + 1
    /\ UNCHANGED <<rev, inM, gen, status, verK, entry, prep, moved, fenceGen, dispatched,
                   crashed, bad>>

Next ==
    \/ \E m \in Missions : Prepare(m) \/ Commit(m) \/ Crash(m)
    \/ Move \/ FenceAnswer \/ ObservedGone \/ Dispatch \/ Report

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* Invariants

TypeOK ==
    /\ status \in Statuses
    /\ rev \in [Missions -> Nat]

\* X has a child row in exactly one mission.
OneParent ==
    inM["M1"] # inM["M2"]

\* A commit never lowers a generation, so a fence is never undone.
GenerationMonotonic ==
    "gen_down" \notin bad

\* A commit never writes a column that changed since its step read it.
NoStaleWriteBack ==
    "stale" \notin bad

\* Once the fence is answered, X runs only as a generation started after it:
\* the row is fenced, waiting to start, lost again, or running a newer one.
FenceRestartHappens ==
    fenceGen >= 0 => (status \in {"fenced", "starting", "lost"}
                      \/ (status = "running" /\ gen > fenceGen))
=============================================================================
