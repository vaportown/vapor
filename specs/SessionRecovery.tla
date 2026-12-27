-------------------------- MODULE SessionRecovery --------------------------
(*
 * [sessions.reopen] [prompt.start] [missions.start-once]
 *
 * Models Rex pane recovery, wrapper lifecycle, and idempotent session starts
 * across three asynchronous actors:
 *   1. The local daemon (`vapord`): task records, `NewSession.key` starts,
 *      `OPENING` keys, `STARTING` and `CLOSING` timers, `mission_receipts`
 *      fencing, `LOST_FACET` / legacy `retained_terminal`, automatic recovery
 *      retry cap (`RecoveryLimit`), and PID+birth wrapper tracking.
 *   2. The Rex server: idempotency table (`rexKeys`) per server instance,
 *      late pane materialization, manual pane close, server restarts, and
 *      in-place program resume (`vapor rex restore`).
 *   3. Wrapper processes: PID + birth incarnation, OS receipt lock, checkpoint
 *      saves, signal vs. hangup exit marks, and OS PID recycling.
 *
 * Fault injection via `Flaw`:
 *   - "none"            : Faithful protocol (all invariants and liveness hold).
 *   - "duplicate"       : Skips receipt lock/key fencing on pane claim; breaks
 *                         SingleLiveOwner.
 *   - "resurrectClosed" : Ignores manual close or refusal during recovery;
 *                         breaks NoResurrectClosedOrRefused.
 *   - "unboundedRetry"  : Skips the automatic recovery cap; breaks
 *                         BoundedRecoveries.
 *   - "pidHijack"       : Re-adopts a recycled PID from watched tasks during
 *                         daemon restart after birth mismatch; breaks
 *                         WrapperOwnershipSound.
 *   - "stuckStart"      : Drops finish_starts / STARTING settlement across
 *                         daemon restart; breaks EventualConvergence.
 *)

EXTENDS Naturals, FiniteSets

CONSTANTS
    Flaw,
    RecoveryLimit,
    MaxInstance,
    MaxKey,
    MaxBirth,
    MaxDaemonRestarts,
    AllowRetainedInit

Pids == {1, 2}
Keys == 1..MaxKey
Instances == 1..MaxInstance
Births == 0..MaxBirth

TaskStates == {
    "none",
    "launching",
    "working",
    "lost_pending",
    "offered",
    "failed",
    "closed",
    "exited",
    "retained"
}

VARIABLES
    \* Actor liveness and Rex server state.
    daemonUp,
    daemonRestarts,
    rexUp,
    rexInstance,
    rexGraceElapsed,
    rexKeys,
    lateOpens,

    \* Wrapper processes (PID + birth incarnation).
    proc,

    \* Durable task and opening state.
    taskState,
    taskOpenKey,
    nextKey,
    taskHasPane,
    taskBound,
    taskPid,
    endedFacet,
    manualClosed,
    wasRecoveryReopen,

    \* Timers (volatile in daemon).
    startingTimer,
    closingTimer,

    \* Receipt file (`.local/state/vapor/starts/<id>`) and OS file lock.
    receipt,
    allowedKey,
    receiptLock,

    \* Checkpoint file (`.local/state/vapor/rex-recovery/<ref>`).
    cpState,
    cpServer,
    cpPid,
    cpBirth,
    cpKilled,
    cpEarlierTerminal,

    \* Recovery cap state and wrapper ownership maps.
    recoveries,
    exhaustedAtLoss,
    daemonWrappers,
    storedWrappers,

    \* Violation witnesses for closed/refused resurrection.
    resurrectedClosed,
    resurrectedRefused

vars == <<
    daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
    rexKeys, lateOpens, proc, taskState, taskOpenKey, nextKey,
    taskHasPane, taskBound, taskPid, endedFacet, manualClosed,
    wasRecoveryReopen, startingTimer, closingTimer, receipt, allowedKey,
    receiptLock, cpState, cpServer, cpPid, cpBirth, cpKilled,
    cpEarlierTerminal, recoveries, exhaustedAtLoss, daemonWrappers,
    storedWrappers, resurrectedClosed, resurrectedRefused
>>

DeadProc(b) == [role |-> "dead", birth |-> b, openKey |-> 0, rexInst |-> 0, registered |-> FALSE]

RunningPids == {p \in Pids : proc[p].role = "running"}
StartingPids == {p \in Pids : proc[p].role = "starting"}

TypeOK ==
    /\ daemonUp \in BOOLEAN
    /\ daemonRestarts \in 0..MaxDaemonRestarts
    /\ rexUp \in BOOLEAN
    /\ rexInstance \in Instances
    /\ rexGraceElapsed \in BOOLEAN
    /\ rexKeys \subseteq Keys
    /\ lateOpens \subseteq Keys
    /\ \A p \in Pids :
        /\ proc[p].role \in {"dead", "starting", "running", "other"}
        /\ proc[p].birth \in Births
        /\ proc[p].openKey \in 0..MaxKey
        /\ proc[p].rexInst \in 0..MaxInstance
        /\ proc[p].registered \in BOOLEAN
    /\ taskState \in TaskStates
    /\ taskOpenKey \in 0..MaxKey
    /\ nextKey \in 1..(MaxKey + 1)
    /\ taskHasPane \in BOOLEAN
    /\ taskBound \in BOOLEAN
    /\ taskPid \in (Pids \cup {0})
    /\ endedFacet \in {"none", "closed"}
    /\ manualClosed \in BOOLEAN
    /\ wasRecoveryReopen \in BOOLEAN
    /\ startingTimer \in {"off", "armed", "expired"}
    /\ closingTimer \in {"off", "waiting"}
    /\ receipt \in {"empty", "claimed", "void", "next"}
    /\ allowedKey \in 0..MaxKey
    /\ receiptLock \in (Pids \cup {0})
    /\ cpState \in {"none", "saved"}
    /\ cpServer \in 0..MaxInstance
    /\ cpPid \in (Pids \cup {0})
    /\ cpBirth \in Births
    /\ cpKilled \in BOOLEAN
    /\ cpEarlierTerminal \in BOOLEAN
    /\ recoveries \in 0..(RecoveryLimit + 1)
    /\ exhaustedAtLoss \in BOOLEAN
    /\ \A p \in Pids : daemonWrappers[p] \in Births
    /\ \A p \in Pids : storedWrappers[p] \in Births
    /\ resurrectedClosed \in BOOLEAN
    /\ resurrectedRefused \in BOOLEAN

InitFresh ==
    /\ daemonUp = TRUE
    /\ daemonRestarts = 0
    /\ rexUp = TRUE
    /\ rexInstance = 1
    /\ rexGraceElapsed = TRUE
    /\ rexKeys = {}
    /\ lateOpens = {}
    /\ proc = [p \in Pids |-> DeadProc(0)]
    /\ taskState = "none"
    /\ taskOpenKey = 0
    /\ nextKey = 1
    /\ taskHasPane = FALSE
    /\ taskBound = FALSE
    /\ taskPid = 0
    /\ endedFacet = "none"
    /\ manualClosed = FALSE
    /\ wasRecoveryReopen = FALSE
    /\ startingTimer = "off"
    /\ closingTimer = "off"
    /\ receipt = "empty"
    /\ allowedKey = 0
    /\ receiptLock = 0
    /\ cpState = "none"
    /\ cpServer = 0
    /\ cpPid = 0
    /\ cpBirth = 0
    /\ cpKilled = FALSE
    /\ cpEarlierTerminal = FALSE
    /\ recoveries = 0
    /\ exhaustedAtLoss = FALSE
    /\ daemonWrappers = [p \in Pids |-> 0]
    /\ storedWrappers = [p \in Pids |-> 0]
    /\ resurrectedClosed = FALSE
    /\ resurrectedRefused = FALSE

(* Legacy 0.7.35 retained terminal: Failed task with LOST_FACET = {at},
   dead old wrapper (PID 1, birth 1), checkpoint on server instance 1 with
   earlier_terminal set. Only admitted once, after Rex upgrades to instance > 1. *)
InitRetained ==
    /\ AllowRetainedInit
    /\ daemonUp = TRUE
    /\ daemonRestarts = 0
    /\ rexUp = TRUE
    /\ rexInstance = 1
    /\ rexGraceElapsed = TRUE
    /\ rexKeys = {}
    /\ lateOpens = {}
    /\ proc = [p \in Pids |-> IF p = 1 THEN DeadProc(1) ELSE DeadProc(0)]
    /\ taskState = "retained"
    /\ taskOpenKey = 0
    /\ nextKey = 2
    /\ taskHasPane = FALSE
    /\ taskBound = TRUE
    /\ taskPid = 1
    /\ endedFacet = "none"
    /\ manualClosed = FALSE
    /\ wasRecoveryReopen = FALSE
    /\ startingTimer = "off"
    /\ closingTimer = "off"
    /\ receipt = "empty"
    /\ allowedKey = 0
    /\ receiptLock = 0
    /\ cpState = "saved"
    /\ cpServer = 1
    /\ cpPid = 1
    /\ cpBirth = 1
    /\ cpKilled = FALSE
    /\ cpEarlierTerminal = TRUE
    /\ recoveries = 0
    /\ exhaustedAtLoss = FALSE
    /\ daemonWrappers = [p \in Pids |-> 0]
    /\ storedWrappers = [p \in Pids |-> 0]
    /\ resurrectedClosed = FALSE
    /\ resurrectedRefused = FALSE

Init == InitFresh \/ InitRetained

\* --- 1. Idempotent NewSession.key starts and retries ---

(* Submit `NewSession.key` from fresh state, or retry after a NEVER_STARTED
   failure with a fresh opening key via `allow(nextKey)`. *)
SubmitStart ==
    /\ daemonUp /\ rexUp /\ ~manualClosed
    /\ \/ /\ taskState = "none"
          /\ taskState' = "launching"
          /\ taskOpenKey' = 1
          /\ nextKey' = 2
          /\ taskHasPane' = FALSE
          /\ taskBound' = FALSE
          /\ startingTimer' = "armed"
          /\ wasRecoveryReopen' = FALSE
          /\ UNCHANGED <<receipt, allowedKey>>
       \/ /\ taskState = "failed"
          /\ ~taskBound
          /\ nextKey <= MaxKey
          /\ receiptLock = 0
          /\ \A p \in Pids : daemonWrappers[p] = 0
          /\ receipt' = "next"
          /\ allowedKey' = nextKey
          /\ taskState' = "launching"
          /\ taskOpenKey' = nextKey
          /\ nextKey' = nextKey + 1
          /\ taskHasPane' = FALSE
          /\ taskBound' = FALSE
          /\ startingTimer' = "armed"
          /\ wasRecoveryReopen' = FALSE
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, proc, taskPid, endedFacet, manualClosed,
        closingTimer, receiptLock, cpState, cpServer, cpPid, cpBirth,
        cpKilled, cpEarlierTerminal, recoveries, exhaustedAtLoss,
        daemonWrappers, storedWrappers, resurrectedClosed, resurrectedRefused
       >>

(* Duplicate start request with the same `NewSession.key` while already
   done (`closed`, `working`, `taskHasPane`, or `taskBound`) is a no-op;
   while `launching` with lost reply (`~taskHasPane`), it shares `SendOpenToRex`
   with the same `taskOpenKey`. *)
DuplicateStartNoop ==
    /\ daemonUp
    /\ (manualClosed \/ taskHasPane \/ taskBound \/ taskState = "closed")
    /\ UNCHANGED vars

(* Daemon sends `open(key = taskOpenKey)` to Rex. Rex deduplicates by
   `rexKeys`. The reply may be delivered (`replyOk = TRUE`) or lost
   (`replyOk = FALSE`, modeling `Opened::Unsure`). *)
SendOpenToRex(replyOk) ==
    /\ daemonUp /\ rexUp
    /\ taskState = "launching" /\ ~taskHasPane /\ ~taskBound
    /\ taskOpenKey \in Keys
    /\ startingTimer = "armed"
    /\ IF taskOpenKey \in rexKeys
       THEN /\ UNCHANGED <<rexKeys, lateOpens>>
            /\ taskHasPane' = replyOk
       ELSE /\ rexKeys' = rexKeys \cup {taskOpenKey}
            /\ lateOpens' = lateOpens \cup {taskOpenKey}
            /\ taskHasPane' = replyOk
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        proc, taskState, taskOpenKey, nextKey, taskBound, taskPid,
        endedFacet, manualClosed, wasRecoveryReopen, startingTimer,
        closingTimer, receipt, allowedKey, receiptLock, cpState, cpServer,
        cpPid, cpBirth, cpKilled, cpEarlierTerminal, recoveries,
        exhaustedAtLoss, daemonWrappers, storedWrappers, resurrectedClosed,
        resurrectedRefused
       >>

(* Rex refuses `open` (for example `code=conflict` full group). Nothing opens. *)
RexRefuseOpen ==
    /\ daemonUp /\ rexUp
    /\ taskState = "launching" /\ ~taskHasPane /\ ~taskBound
    /\ taskOpenKey \in Keys /\ taskOpenKey \notin rexKeys
    /\ startingTimer = "armed"
    /\ startingTimer' = "off"
    /\ taskState' = IF wasRecoveryReopen THEN "offered" ELSE "failed"
    /\ wasRecoveryReopen' = FALSE
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, proc, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, endedFacet, manualClosed, closingTimer,
        receipt, allowedKey, receiptLock, cpState, cpServer, cpPid,
        cpBirth, cpKilled, cpEarlierTerminal, recoveries, exhaustedAtLoss,
        daemonWrappers, storedWrappers, resurrectedClosed, resurrectedRefused
       >>

\* --- 2. Rex pane materialization and wrapper lifecycle ---

(* Rex materializes a queued pane for key `k` and spawns wrapper `p`. *)
PaneSpawnWrapper(k, p) ==
    /\ rexUp
    /\ k \in lateOpens
    /\ p \in Pids
    /\ proc[p].role = "dead"
    /\ proc[p].birth < MaxBirth
    /\ lateOpens' = lateOpens \ {k}
    /\ proc' = [proc EXCEPT ![p] = [
            role |-> "starting",
            birth |-> proc[p].birth + 1,
            openKey |-> k,
            rexInst |-> rexInstance,
            registered |-> FALSE
       ]]
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, taskState, taskOpenKey, nextKey, taskHasPane, taskBound,
        taskPid, endedFacet, manualClosed, wasRecoveryReopen, startingTimer,
        closingTimer, receipt, allowedKey, receiptLock, cpState, cpServer,
        cpPid, cpBirth, cpKilled, cpEarlierTerminal, recoveries,
        exhaustedAtLoss, daemonWrappers, storedWrappers, resurrectedClosed,
        resurrectedRefused
       >>

(* Wrapper `p` calls `mission_receipts::hold(openKey, p)` before starting
   the client. At most one wrapper can claim an opening; a fenced (`void`)
   or superseded (`next` with another key) opening forces exit. *)
WrapperClaimAndStart(p) ==
    /\ p \in Pids
    /\ proc[p].role = "starting"
    /\ proc[p].openKey \in Keys
    /\ LET canClaim ==
            IF Flaw = "duplicate" THEN TRUE
            ELSE /\ receiptLock = 0
                 /\ (receipt = "empty" \/ (receipt = "next" /\ allowedKey = proc[p].openKey))
       IN IF canClaim
          THEN /\ proc' = [proc EXCEPT ![p].role = "running"]
               /\ receipt' = "claimed"
               /\ receiptLock' = p
               /\ resurrectedClosed' = (resurrectedClosed \/ manualClosed)
               /\ resurrectedRefused' = (resurrectedRefused \/ taskState = "offered")
          ELSE /\ proc' = [proc EXCEPT ![p] = DeadProc(proc[p].birth)]
               /\ UNCHANGED <<receipt, receiptLock, resurrectedClosed, resurrectedRefused>>
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, taskState, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, endedFacet, manualClosed, wasRecoveryReopen,
        startingTimer, closingTimer, allowedKey, cpState, cpServer, cpPid,
        cpBirth, cpKilled, cpEarlierTerminal, recoveries, exhaustedAtLoss,
        daemonWrappers, storedWrappers
       >>

(* Wrapper `p` registers with daemon (`attach_launch` + `register_wrapper`)
   and writes its initial recovery checkpoint. *)
WrapperAttach(p) ==
    /\ daemonUp
    /\ p \in Pids
    /\ proc[p].role = "running"
    /\ ~proc[p].registered
    /\ proc[p].openKey \in Keys
    /\ ~manualClosed
    /\ taskState = "launching"
    /\ proc' = [proc EXCEPT ![p].registered = TRUE]
    /\ taskState' = "working"
    /\ taskHasPane' = TRUE
    /\ taskBound' = TRUE
    /\ taskPid' = p
    /\ endedFacet' = "none"
    /\ startingTimer' = "off"
    /\ wasRecoveryReopen' = FALSE
    /\ daemonWrappers' = [daemonWrappers EXCEPT ![p] = proc[p].birth]
    /\ storedWrappers' = [storedWrappers EXCEPT ![p] = proc[p].birth]
    /\ cpState' = "saved"
    /\ cpServer' = proc[p].rexInst
    /\ cpPid' = p
    /\ cpBirth' = proc[p].birth
    /\ cpKilled' = FALSE
    /\ cpEarlierTerminal' = FALSE
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, taskOpenKey, nextKey, manualClosed,
        closingTimer, receipt, allowedKey, receiptLock, recoveries,
        exhaustedAtLoss, resurrectedClosed, resurrectedRefused
       >>

\* --- 3. STARTING timer and settlement ---

StartingTimerExpire ==
    /\ daemonUp
    /\ taskState = "launching"
    /\ ~taskBound
    /\ startingTimer = "armed"
    /\ startingTimer' = "expired"
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, proc, taskState, taskOpenKey, nextKey,
        taskHasPane, taskBound, taskPid, endedFacet, manualClosed,
        wasRecoveryReopen, closingTimer, receipt, allowedKey, receiptLock,
        cpState, cpServer, cpPid, cpBirth, cpKilled, cpEarlierTerminal,
        recoveries, exhaustedAtLoss, daemonWrappers, storedWrappers,
        resurrectedClosed, resurrectedRefused
       >>

(* `settle_locked` / `settle_timeout`: calls `fence` if no wrapper registered
   in time. Never fails a task whose wrapper already holds the receipt lock,
   and re-arms the timer while that wrapper has not attached yet so a crash
   before `attach` still settles. *)
SettleTimeout ==
    /\ daemonUp
    /\ taskState = "launching"
    /\ startingTimer = "expired"
    /\ IF taskBound
       THEN /\ startingTimer' = "off"
            /\ UNCHANGED <<taskState, wasRecoveryReopen, receipt>>
       ELSE IF receiptLock # 0 /\ proc[receiptLock].role = "running"
            THEN /\ startingTimer' = IF Flaw = "stuckStart" THEN "off" ELSE "armed"
                 /\ UNCHANGED <<taskState, wasRecoveryReopen, receipt>>
            ELSE /\ startingTimer' = "off"
                 /\ receipt' = IF receipt \in {"empty", "next", "void"} THEN "void" ELSE receipt
                 /\ taskState' = IF wasRecoveryReopen THEN "offered" ELSE "failed"
                 /\ wasRecoveryReopen' = FALSE
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, proc, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, endedFacet, manualClosed, closingTimer,
        allowedKey, receiptLock, cpState, cpServer, cpPid, cpBirth,
        cpKilled, cpEarlierTerminal, recoveries, exhaustedAtLoss,
        daemonWrappers, storedWrappers, resurrectedClosed, resurrectedRefused
       >>

\* --- 4. Manual close, CLOSING timer, clean exit, and crash ---

(* Person closes the pane in Rex or via `actions::close`. Never sets
   `cpKilled`. Fences an unclaimed start and arms `closingTimer` if a
   wrapper is still running. *)
ManualClose ==
    /\ daemonUp /\ rexUp /\ ~manualClosed
    /\ taskState \in {"launching", "working", "lost_pending", "offered", "retained"}
    /\ manualClosed' = TRUE
    /\ endedFacet' = "closed"
    /\ startingTimer' = "off"
    /\ wasRecoveryReopen' = FALSE
    /\ receipt' = IF taskState = "launching" /\ receiptLock = 0 /\ receipt \in {"empty", "next"}
                  THEN "void" ELSE receipt
    /\ IF RunningPids # {}
       THEN /\ closingTimer' = "waiting"
            /\ UNCHANGED <<taskState, cpState, cpKilled>>
       ELSE /\ closingTimer' = "off"
            /\ taskState' = "closed"
            /\ cpState' = "none"
            /\ cpKilled' = FALSE
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, proc, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, allowedKey, receiptLock, cpServer, cpPid,
        cpBirth, cpEarlierTerminal, recoveries, exhaustedAtLoss,
        daemonWrappers, storedWrappers, resurrectedClosed, resurrectedRefused
       >>

(* Wrapper exits after SIGHUP / `CLOSING` grace timeout. *)
WrapperExitAfterClose(p) ==
    /\ p \in Pids
    /\ proc[p].role = "running"
    /\ manualClosed
    /\ proc' = [proc EXCEPT ![p] = DeadProc(proc[p].birth)]
    /\ receiptLock' = IF receiptLock = p THEN 0 ELSE receiptLock
    /\ closingTimer' = IF RunningPids \ {p} = {} THEN "off" ELSE "waiting"
    /\ daemonWrappers' = IF daemonUp THEN [daemonWrappers EXCEPT ![p] = 0] ELSE daemonWrappers
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, taskState, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, endedFacet, manualClosed, wasRecoveryReopen,
        startingTimer, receipt, allowedKey, cpState, cpServer, cpPid,
        cpBirth, cpKilled, cpEarlierTerminal, recoveries, exhaustedAtLoss,
        storedWrappers, resurrectedClosed, resurrectedRefused
       >>

(* Clean client exit: clears checkpoint (`clear_own`) and marks task exited. *)
WrapperCleanExit(p) ==
    /\ daemonUp
    /\ p \in Pids
    /\ proc[p].role = "running" /\ proc[p].registered
    /\ ~manualClosed
    /\ taskState = "working"
    /\ proc' = [proc EXCEPT ![p] = DeadProc(proc[p].birth)]
    /\ receiptLock' = IF receiptLock = p THEN 0 ELSE receiptLock
    /\ taskState' = "exited"
    /\ cpState' = "none"
    /\ cpKilled' = FALSE
    /\ daemonWrappers' = [daemonWrappers EXCEPT ![p] = 0]
    /\ storedWrappers' = [storedWrappers EXCEPT ![p] = 0]
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, taskOpenKey, nextKey, taskHasPane, taskBound,
        taskPid, endedFacet, manualClosed, wasRecoveryReopen, startingTimer,
        closingTimer, receipt, allowedKey, cpServer, cpPid, cpBirth,
        cpEarlierTerminal, recoveries, exhaustedAtLoss, resurrectedClosed,
        resurrectedRefused
       >>

(* Abrupt wrapper death: SIGKILL (`bySignal = FALSE`) or SIGTERM/SIGINT
   (`bySignal = TRUE`, which writes the `.ended` signal mark beside the
   checkpoint). Checkpoint remains on disk. *)
WrapperCrash(p, bySignal) ==
    /\ p \in Pids
    /\ proc[p].role = "running"
    /\ ~manualClosed
    /\ proc' = [proc EXCEPT ![p] = DeadProc(proc[p].birth)]
    /\ receiptLock' = IF receiptLock = p THEN 0 ELSE receiptLock
    /\ cpKilled' = IF bySignal /\ cpState = "saved" /\ cpPid = p /\ cpBirth = proc[p].birth
                   THEN TRUE ELSE cpKilled
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, taskState, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, endedFacet, manualClosed, wasRecoveryReopen,
        startingTimer, closingTimer, receipt, allowedKey, cpState, cpServer,
        cpPid, cpBirth, cpEarlierTerminal, recoveries, exhaustedAtLoss,
        daemonWrappers, storedWrappers, resurrectedClosed, resurrectedRefused
       >>

(* OS recycles a dead wrapper's PID to an unrelated live process with a new
   birth incarnation. *)
OsRecyclePid(p) ==
    /\ p \in Pids
    /\ proc[p].role = "dead"
    /\ storedWrappers[p] > 0
    /\ proc[p].birth < MaxBirth
    /\ proc' = [proc EXCEPT ![p] = [
            role |-> "other",
            birth |-> proc[p].birth + 1,
            openKey |-> 0,
            rexInst |-> 0,
            registered |-> FALSE
       ]]
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, taskState, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, endedFacet, manualClosed, wasRecoveryReopen,
        startingTimer, closingTimer, receipt, allowedKey, receiptLock,
        cpState, cpServer, cpPid, cpBirth, cpKilled, cpEarlierTerminal,
        recoveries, exhaustedAtLoss, daemonWrappers, storedWrappers,
        resurrectedClosed, resurrectedRefused
       >>

\* --- 5. Reaping, Rex restarts, in-place restore, and daemon recovery ---

(* Daemon reaps a dead wrapper (`reap_dead_tasks`), a birth-mismatched
   recycled PID (`reap_reused_pids`), or a manually closed launch whose
   unattached wrapper exited. *)
ReapDeadTask ==
    /\ daemonUp
    /\ \/ /\ taskState = "launching"
          /\ manualClosed
          /\ RunningPids = {}
          /\ taskState' = "closed"
          /\ cpState' = "none"
          /\ cpKilled' = FALSE
          /\ closingTimer' = "off"
          /\ UNCHANGED <<daemonWrappers, storedWrappers, endedFacet, exhaustedAtLoss>>
       \/ /\ taskState = "working"
          /\ taskPid \in Pids
          /\ \/ proc[taskPid].role = "dead"
             \/ (proc[taskPid].role = "other" /\ storedWrappers[taskPid] > 0
                 /\ proc[taskPid].birth # storedWrappers[taskPid])
          /\ daemonWrappers' = [daemonWrappers EXCEPT ![taskPid] = 0]
          /\ storedWrappers' = [storedWrappers EXCEPT ![taskPid] = 0]
          /\ IF manualClosed /\ ~cpKilled
             THEN /\ taskState' = "closed"
                  /\ cpState' = "none"
                  /\ cpKilled' = FALSE
                  /\ closingTimer' = "off"
                  /\ UNCHANGED <<endedFacet, exhaustedAtLoss>>
             ELSE IF cpState = "saved" /\ cpPid = taskPid
                  THEN /\ taskState' = "lost_pending"
                       /\ endedFacet' = "none"
                       /\ exhaustedAtLoss' = (recoveries >= RecoveryLimit)
                       /\ UNCHANGED <<cpState, cpKilled, closingTimer>>
                  ELSE /\ taskState' = "offered"
                       /\ UNCHANGED <<cpState, cpKilled, closingTimer, endedFacet, exhaustedAtLoss>>
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, proc, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, manualClosed, wasRecoveryReopen, startingTimer,
        receipt, allowedKey, receiptLock, cpServer, cpPid, cpBirth,
        cpEarlierTerminal, recoveries, resurrectedClosed, resurrectedRefused
       >>

(* Rex server crashes or shuts down: kills every wrapper in its panes and
   forgets transient idempotency keys and queued opens. *)
RexCrash ==
    /\ rexUp /\ rexInstance < MaxInstance
    /\ rexUp' = FALSE
    /\ rexGraceElapsed' = FALSE
    /\ rexKeys' = {}
    /\ lateOpens' = {}
    /\ proc' = [p \in Pids |->
            IF proc[p].role \in {"starting", "running"} /\ proc[p].rexInst = rexInstance
            THEN DeadProc(proc[p].birth)
            ELSE proc[p]]
    /\ receiptLock' = IF receiptLock \in Pids /\ proc[receiptLock].rexInst = rexInstance
                      THEN 0 ELSE receiptLock
    /\ closingTimer' = IF \E p \in Pids :
                            proc[p].role = "running" /\ proc[p].rexInst # rexInstance
                       THEN closingTimer ELSE "off"
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexInstance, taskState, taskOpenKey,
        nextKey, taskHasPane, taskBound, taskPid, endedFacet, manualClosed,
        wasRecoveryReopen, startingTimer, receipt, allowedKey, cpState,
        cpServer, cpPid, cpBirth, cpKilled, cpEarlierTerminal, recoveries,
        exhaustedAtLoss, daemonWrappers, storedWrappers, resurrectedClosed,
        resurrectedRefused
       >>

RexStart ==
    /\ ~rexUp /\ rexInstance < MaxInstance
    /\ rexUp' = TRUE
    /\ rexInstance' = rexInstance + 1
    /\ rexGraceElapsed' = FALSE
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexKeys, lateOpens, proc, taskState,
        taskOpenKey, nextKey, taskHasPane, taskBound, taskPid, endedFacet,
        manualClosed, wasRecoveryReopen, startingTimer, closingTimer,
        receipt, allowedKey, receiptLock, cpState, cpServer, cpPid,
        cpBirth, cpKilled, cpEarlierTerminal, recoveries, exhaustedAtLoss,
        daemonWrappers, storedWrappers, resurrectedClosed, resurrectedRefused
       >>

RexGraceElapse ==
    /\ rexUp /\ ~rexGraceElapsed
    /\ rexGraceElapsed' = TRUE
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexKeys, lateOpens,
        proc, taskState, taskOpenKey, nextKey, taskHasPane, taskBound,
        taskPid, endedFacet, manualClosed, wasRecoveryReopen, startingTimer,
        closingTimer, receipt, allowedKey, receiptLock, cpState, cpServer,
        cpPid, cpBirth, cpKilled, cpEarlierTerminal, recoveries,
        exhaustedAtLoss, daemonWrappers, storedWrappers, resurrectedClosed,
        resurrectedRefused
       >>

(* Rex spawns an in-place restore wrapper (`vapor rex restore <ref>`,
   modeled as `openKey = 0`) in the saved pane after a Rex restart, or
   erroneously on the same server for a retained terminal. *)
RexSpawnRestore(p) ==
    /\ rexUp
    /\ cpState = "saved"
    /\ (rexInstance > cpServer \/ taskState = "retained")
    /\ p \in Pids
    /\ proc[p].role = "dead"
    /\ proc[p].birth < MaxBirth
    /\ ~(\E q \in Pids : proc[q].role = "starting" /\ proc[q].openKey = 0)
    /\ proc' = [proc EXCEPT ![p] = [
            role |-> "starting",
            birth |-> proc[p].birth + 1,
            openKey |-> 0,
            rexInst |-> rexInstance,
            registered |-> FALSE
       ]]
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, taskState, taskOpenKey, nextKey, taskHasPane,
        taskBound, taskPid, endedFacet, manualClosed, wasRecoveryReopen,
        startingTimer, closingTimer, receipt, allowedKey, receiptLock,
        cpState, cpServer, cpPid, cpBirth, cpKilled, cpEarlierTerminal,
        recoveries, exhaustedAtLoss, daemonWrappers, storedWrappers,
        resurrectedClosed, resurrectedRefused
       >>

(* `DaemonState::claim_rex_restore`: validates checkpoint, processes_gone,
   competing owners, manual-close / refusal state, legacy `retained_terminal`
   after-upgrade rule, and the shared `RecoveryLimit` cap. *)
ClaimRexRestore(p) ==
    /\ daemonUp /\ rexUp
    /\ p \in Pids
    /\ proc[p].role = "starting" /\ proc[p].openKey = 0
    /\ LET cpValid == cpState = "saved"
           procsGone == RunningPids = {}
           afterUpgrade == cpEarlierTerminal /\ rexInstance > cpServer
           stateEligible == \/ taskState \in {"working", "lost_pending"}
                            \/ (taskState = "retained" /\ afterUpgrade)
           notClosed == ~manualClosed /\ (endedFacet # "closed" \/ cpKilled)
           withinLimit == IF Flaw = "unboundedRetry"
                          THEN recoveries <= RecoveryLimit
                          ELSE ~exhaustedAtLoss /\ recoveries < RecoveryLimit
           admitted ==
                IF Flaw = "resurrectClosed"
                THEN cpValid /\ procsGone /\ (stateEligible \/ taskState = "offered") /\ withinLimit
                ELSE cpValid /\ procsGone /\ stateEligible /\ notClosed /\ withinLimit
       IN IF admitted
          THEN /\ proc' = [proc EXCEPT ![p].role = "running", ![p].registered = TRUE]
               /\ taskState' = "working"
               /\ taskHasPane' = TRUE
               /\ taskBound' = TRUE
               /\ taskPid' = p
               /\ endedFacet' = "none"
               /\ startingTimer' = "off"
               /\ closingTimer' = "off"
               /\ wasRecoveryReopen' = FALSE
               /\ exhaustedAtLoss' = FALSE
               /\ recoveries' = recoveries + 1
               /\ daemonWrappers' = [daemonWrappers EXCEPT ![p] = proc[p].birth]
               /\ storedWrappers' = [storedWrappers EXCEPT ![p] = proc[p].birth]
               /\ cpState' = "saved"
               /\ cpServer' = rexInstance
               /\ cpPid' = p
               /\ cpBirth' = proc[p].birth
               /\ cpKilled' = FALSE
               /\ cpEarlierTerminal' = FALSE
               /\ resurrectedClosed' = (resurrectedClosed \/ manualClosed)
               /\ resurrectedRefused' = (resurrectedRefused \/ taskState = "offered")
          ELSE /\ proc' = [proc EXCEPT ![p] = DeadProc(proc[p].birth)]
               /\ UNCHANGED <<
                    taskState, taskHasPane, taskBound, taskPid, endedFacet,
                    startingTimer, closingTimer, wasRecoveryReopen,
                    exhaustedAtLoss, recoveries, daemonWrappers,
                    storedWrappers, cpState, cpServer, cpPid, cpBirth,
                    cpKilled, cpEarlierTerminal, resurrectedClosed,
                    resurrectedRefused
                  >>
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, taskOpenKey, nextKey, manualClosed,
        receipt, allowedKey, receiptLock
       >>

(* `DaemonState::recover_lost_session`: waits for a restarted Rex server's
   grace window, closes manually closed panes, stops at `RecoveryLimit`,
   or spends the checkpoint and opens a replacement pane via `actions::reopen`. *)
RecoverLostSession ==
    /\ daemonUp /\ rexUp
    /\ taskState = "lost_pending"
    /\ (rexInstance = cpServer \/ rexGraceElapsed)
    /\ RunningPids = {} /\ StartingPids = {}
    /\ IF manualClosed /\ ~cpKilled /\ Flaw # "resurrectClosed"
       THEN /\ taskState' = "closed"
            /\ cpState' = "none"
            /\ cpKilled' = FALSE
            /\ UNCHANGED <<
                taskOpenKey, nextKey, taskHasPane, taskBound, taskPid,
                endedFacet, wasRecoveryReopen, startingTimer, receipt,
                allowedKey, recoveries, exhaustedAtLoss, resurrectedClosed,
                resurrectedRefused
               >>
       ELSE IF (Flaw # "unboundedRetry" /\ (exhaustedAtLoss \/ recoveries >= RecoveryLimit))
               \/ recoveries > RecoveryLimit
               \/ cpState # "saved"
               \/ nextKey > MaxKey
       THEN /\ taskState' = "offered"
            /\ UNCHANGED <<
                taskOpenKey, nextKey, taskHasPane, taskBound, taskPid,
                endedFacet, wasRecoveryReopen, startingTimer, receipt,
                allowedKey, cpState, cpKilled, recoveries, exhaustedAtLoss,
                resurrectedClosed, resurrectedRefused
               >>
       ELSE /\ receiptLock = 0
            /\ recoveries' = recoveries + 1
            /\ receipt' = "next"
            /\ allowedKey' = nextKey
            /\ taskState' = "launching"
            /\ taskOpenKey' = nextKey
            /\ nextKey' = nextKey + 1
            /\ taskHasPane' = FALSE
            /\ taskBound' = FALSE
            /\ taskPid' = 0
            /\ endedFacet' = "none"
            /\ startingTimer' = "armed"
            /\ wasRecoveryReopen' = TRUE
            /\ exhaustedAtLoss' = FALSE
            /\ cpState' = "none"
            /\ cpKilled' = FALSE
            /\ resurrectedClosed' = (resurrectedClosed \/ manualClosed)
            /\ UNCHANGED resurrectedRefused
    /\ UNCHANGED <<
        daemonUp, daemonRestarts, rexUp, rexInstance, rexGraceElapsed,
        rexKeys, lateOpens, proc, manualClosed, closingTimer, receiptLock,
        cpServer, cpPid, cpBirth, cpEarlierTerminal, daemonWrappers,
        storedWrappers
       >>

\* --- 6. Daemon upgrade / restart ---

DaemonCrash ==
    /\ daemonUp /\ daemonRestarts < MaxDaemonRestarts
    /\ daemonUp' = FALSE
    /\ daemonRestarts' = daemonRestarts + 1
    /\ daemonWrappers' = [p \in Pids |-> 0]
    /\ startingTimer' = "off"
    /\ closingTimer' = "off"
    /\ UNCHANGED <<
        rexUp, rexInstance, rexGraceElapsed, rexKeys, lateOpens, proc,
        taskState, taskOpenKey, nextKey, taskHasPane, taskBound, taskPid,
        endedFacet, manualClosed, wasRecoveryReopen, receipt, allowedKey,
        receiptLock, cpState, cpServer, cpPid, cpBirth, cpKilled,
        cpEarlierTerminal, recoveries, exhaustedAtLoss, storedWrappers,
        resurrectedClosed, resurrectedRefused
       >>

(* Daemon restarts and runs `reap_reused_pids`, `recall_wrappers`, and
   `finish_starts`. *)
DaemonStart ==
    /\ ~daemonUp
    /\ daemonUp' = TRUE
    /\ LET reusedPid ==
            /\ taskState = "working"
            /\ taskPid \in Pids
            /\ proc[taskPid].role = "other"
            /\ storedWrappers[taskPid] > 0
            /\ proc[taskPid].birth # storedWrappers[taskPid]
           kept(p) ==
            IF storedWrappers[p] > 0 /\ proc[p].role = "running" /\ proc[p].birth = storedWrappers[p]
            THEN storedWrappers[p]
            ELSE 0
       IN /\ IF Flaw = "pidHijack"
             THEN \* Buggy recall_wrappers: drops mismatched stored row, then
                  \* re-adopts the live recycled PID from watched_tasks!
                  /\ daemonWrappers' = [p \in Pids |->
                        IF kept(p) > 0 THEN kept(p)
                        ELSE IF taskState = "working" /\ taskPid = p /\ proc[p].role # "dead"
                             THEN proc[p].birth
                             ELSE 0]
                  /\ storedWrappers' = daemonWrappers'
                  /\ UNCHANGED <<taskState, cpState, cpKilled, endedFacet, exhaustedAtLoss>>
             ELSE \* Faithful: reap_reused_pids settles recycled PIDs and
                  \* recall_wrappers never adopts a birth-mismatched PID.
                  /\ daemonWrappers' = [p \in Pids |-> kept(p)]
                  /\ storedWrappers' = [p \in Pids |-> kept(p)]
                  /\ IF reusedPid
                     THEN IF manualClosed /\ ~cpKilled
                          THEN /\ taskState' = "closed"
                               /\ cpState' = "none"
                               /\ cpKilled' = FALSE
                               /\ UNCHANGED <<endedFacet, exhaustedAtLoss>>
                          ELSE IF cpState = "saved" /\ cpPid = taskPid
                               THEN /\ taskState' = "lost_pending"
                                    /\ endedFacet' = "none"
                                    /\ exhaustedAtLoss' = (recoveries >= RecoveryLimit)
                                    /\ UNCHANGED <<cpState, cpKilled>>
                               ELSE /\ taskState' = "offered"
                                    /\ UNCHANGED <<cpState, cpKilled, endedFacet, exhaustedAtLoss>>
                     ELSE UNCHANGED <<taskState, cpState, cpKilled, endedFacet, exhaustedAtLoss>>
          /\ startingTimer' =
                IF taskState = "launching" /\ ~taskBound /\ endedFacet = "none" /\ Flaw # "stuckStart"
                THEN "armed"
                ELSE "off"
          /\ closingTimer' = IF manualClosed /\ RunningPids # {} THEN "waiting" ELSE "off"
    /\ UNCHANGED <<
        daemonRestarts, rexUp, rexInstance, rexGraceElapsed, rexKeys,
        lateOpens, proc, taskOpenKey, nextKey, taskHasPane, taskBound,
        taskPid, manualClosed, wasRecoveryReopen, receipt, allowedKey,
        receiptLock, cpServer, cpPid, cpBirth, cpEarlierTerminal,
        recoveries, resurrectedClosed, resurrectedRefused
       >>

Next ==
    \/ SubmitStart
    \/ DuplicateStartNoop
    \/ \E ok \in BOOLEAN : SendOpenToRex(ok)
    \/ RexRefuseOpen
    \/ \E k \in Keys, p \in Pids : PaneSpawnWrapper(k, p)
    \/ \E p \in Pids : WrapperClaimAndStart(p)
    \/ \E p \in Pids : WrapperAttach(p)
    \/ StartingTimerExpire
    \/ SettleTimeout
    \/ ManualClose
    \/ \E p \in Pids : WrapperExitAfterClose(p)
    \/ \E p \in Pids : WrapperCleanExit(p)
    \/ \E p \in Pids, sig \in BOOLEAN : WrapperCrash(p, sig)
    \/ \E p \in Pids : OsRecyclePid(p)
    \/ ReapDeadTask
    \/ RexCrash
    \/ RexStart
    \/ RexGraceElapse
    \/ \E p \in Pids : RexSpawnRestore(p)
    \/ \E p \in Pids : ClaimRexRestore(p)
    \/ RecoverLostSession
    \/ DaemonCrash
    \/ DaemonStart

Spec ==
    /\ Init
    /\ [][Next]_vars
    /\ WF_vars(SendOpenToRex(TRUE))
    /\ WF_vars(StartingTimerExpire)
    /\ WF_vars(SettleTimeout)
    /\ WF_vars(ReapDeadTask)
    /\ WF_vars(RexGraceElapse)
    /\ WF_vars(RecoverLostSession)
    /\ \A p \in Pids : WF_vars(WrapperClaimAndStart(p))
    /\ \A p \in Pids : WF_vars(WrapperAttach(p))
    /\ \A p \in Pids : WF_vars(WrapperExitAfterClose(p))
    /\ \A p \in Pids : WF_vars(ClaimRexRestore(p))

-----------------------------------------------------------------------------
(* Safety invariants *)

\* At most one live client/wrapper owns the session key and resumable
\* conversation at any time, and any registered wrapper matches taskPid.
SingleLiveOwner ==
    /\ Cardinality(RunningPids) <= 1
    /\ \A p \in Pids :
        (proc[p].role = "running" /\ proc[p].registered) => taskPid = p

\* No recycled unrelated PID is ever recorded with its own birth as the
\* session's wrapper in memory or in SQLite.
WrapperOwnershipSound ==
    /\ \A p \in Pids :
        (daemonWrappers[p] > 0 /\ proc[p].role = "other")
            => daemonWrappers[p] # proc[p].birth
    /\ \A p \in Pids :
        (storedWrappers[p] > 0 /\ proc[p].role = "other")
            => storedWrappers[p] # proc[p].birth

\* Zero resurrection of a manually closed or refused/offered session.
NoResurrectClosedOrRefused ==
    /\ ~resurrectedClosed
    /\ ~resurrectedRefused
    /\ (manualClosed /\ taskState = "closed") => RunningPids = {}
    /\ taskState = "offered" => RunningPids = {}

\* Automatic recovery count stays strictly bounded by RecoveryLimit.
BoundedRecoveries ==
    recoveries <= RecoveryLimit

-----------------------------------------------------------------------------
(* Liveness *)

\* A converged session has no in-flight timers or starting wrappers, and is
\* either working with its single live registered wrapper or settled.
Converged ==
    /\ StartingPids = {}
    /\ startingTimer = "off"
    /\ closingTimer = "off"
    /\ \/ /\ taskState = "working"
          /\ endedFacet = "none"
          /\ taskPid \in Pids
          /\ proc[taskPid].role = "running"
          /\ proc[taskPid].registered
          /\ daemonWrappers[taskPid] = proc[taskPid].birth
       \/ /\ taskState \in {"none", "closed", "exited", "offered", "failed", "retained"}
          /\ RunningPids = {}

\* Once both the daemon and Rex stay up, enabled recovery and settlement
\* actions drive every session to a converged state.
EventualConvergence ==
    (<>[](daemonUp /\ rexUp)) => <>[]Converged

=============================================================================
