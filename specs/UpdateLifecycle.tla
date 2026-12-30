--------------------------- MODULE UpdateLifecycle ---------------------------
(*
 * Copyright 2026 XTE Industries LLC
 * SPDX-License-Identifier: MIT
 *
 * Formal TLA+ specification of Vapor's auto-update, manual update, manual and
 * withdrawn rollback, multi-step filesystem crash recovery, and daemon drain
 * before the daemon starts `current` in its own place (`restart_process`).
 *
 * Models:
 *   - Concurrent background auto-update (`crates/vapor-update/src/lib.rs`),
 *     manual `vapor update`, manual `vapor update --rollback`, and automatic
 *     withdrawn-release rollback serialized by `.update.lock`.
 *   - Multi-step rollback and install filesystem transitions (`rollback.json`,
 *     `config.toml`, `current` symlink, `install.json`) with crash injection
 *     between every step and second-rollback `paused_folder` preservation
 *     (`crates/vapor-update/src/rollback.rs`).
 *   - Daemon drain (`crates/vapord/src/update.rs`, `missions/desk.rs`,
 *     `landing.rs`): `missions::hold` plus two consecutive quiet ticks
 *     (`Wait::over`) guarding active mission manager turns and PR landings.
 *)

EXTENDS Integers, FiniteSets

CONSTANTS
    MaxVersion,     \* Highest version number (e.g., 3)
    MaxGen,         \* Highest folder generation per version (e.g., 2)
    Flaw            \* "none", "interrupt_job", "single_tick", "allow_downgrade",
                    \* "reinstall_paused", "install_blocked", "drop_paused_folder"

Versions == 1..MaxVersion
Gens == 1..MaxGen
Folders == [ver : Versions, gen : Gens]
Modes == {"auto", "notify", "off"}
Locks == {"none", "bg", "cli"}
BgStates == {"idle", "fetched", "staged", "activated"}
CliOps == {"none", "install", "manual_rollback", "withdrawn_rollback"}
CliSteps == {"none", "staged", "wrote_note", "paused_config", "activated"}
MissionPhases == {"idle", "starting", "thinking"}
SwitchKinds == {"none", "upgrade", "manual_rollback", "withdrawn_rollback"}

NoNote == [present |-> FALSE, to |-> 1, paused_ver |-> 0, paused_gen |-> 0]
NoteRecords ==
    [present : BOOLEAN, to : Versions, paused_ver : 0..MaxVersion, paused_gen : 0..MaxGen]

VARIABLES
    \* On-disk release layout and configuration state
    kept,               \* [Versions -> 0..MaxGen]: latest complete folder gen per version
    current,            \* [ver, gen]: atomic `current` symlink target
    receipt,            \* Versions: `install.json` version
    config_mode,        \* Modes: `[update].mode` in `config.toml`
    rollback_note,      \* NoteRecords: `rollback.json`
    blocked,            \* SUBSET Versions: withdrawn releases from update endpoint

    \* Lock and in-progress updater transactions
    lock,               \* Locks: `.update.lock` owner
    bg_state,           \* BgStates: background auto-update phase
    bg_target,          \* 0..MaxVersion: version targeted by background auto-update
    bg_was_blocked,     \* BOOLEAN: whether `bg_target` was in `blocked` at check time
    cli_op,             \* CliOps: active CLI / withdrawn-rollback operation
    cli_step,           \* CliSteps: filesystem step within active `cli_op`
    cli_target,         \* 0..MaxVersion: version targeted by `cli_op`

    \* Running `vapord` process, active jobs, and drain state
    daemon,             \* Folders: release folder running in `vapord`
    mission_held,       \* BOOLEAN: `missions::hold` flag
    wait_quiet,         \* BOOLEAN: `Wait.quiet` from previous tick
    mission_phase,      \* MissionPhases: 2-step turn startup ("idle"->"starting"->"thinking")
    landing_busy,       \* BOOLEAN: active PR landing step (`landing_notes().in_progress() > 0`)

    \* Ghost state for safety invariants
    paused_releases,    \* SUBSET Folders: folders paused by a completed manual rollback
    restarted_with_job, \* BOOLEAN: TRUE if daemon restarted while a job was starting/active
    auto_violated,      \* BOOLEAN: TRUE if auto-update activated while paused or blocked
    last_switch_kind    \* SwitchKinds: reason for the most recent `current` switch

vars == <<
    kept, current, receipt, config_mode, rollback_note, blocked,
    lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
    daemon, mission_held, wait_quiet, mission_phase, landing_busy,
    paused_releases, restarted_with_job, auto_violated, last_switch_kind
>>

-----------------------------------------------------------------------------
(* Helpers *)

Pending == current # daemon

\* Running jobs visible to `vapord::update::running_jobs(state)`:
\* A mission turn in "starting" has read `held() = FALSE` in `Desk::look`
\* but has not yet published `usage::note_turns(1)`.
VisibleJobs == (mission_phase = "thinking") \/ landing_busy

\* True work that a restart would interrupt, including an in-flight turn start.
AnyJobActive == (mission_phase # "idle") \/ landing_busy

\* Candidate versions older than `from` that are kept on disk and not blocked.
RollbackCandidates(from) ==
    {v \in Versions : v < from /\ kept[v] > 0 /\ v \notin blocked}

\* Newest kept unblocked release older than `from` (`Layout::rollback_target`).
HasRollbackTarget(from) == RollbackCandidates(from) # {}

RollbackTarget(from) ==
    CHOOSE v \in RollbackCandidates(from) :
        \A w \in RollbackCandidates(from) : w <= v

-----------------------------------------------------------------------------
(* Initial State *)

\* Start with versions 1 and 2 kept on disk, `current` and `vapord` at (2, 1),
\* `config.toml` in `auto` mode, version 3 available to install, and no jobs.
Init ==
    /\ kept = [v \in Versions |-> IF v <= 2 THEN 1 ELSE 0]
    /\ current = [ver |-> 2, gen |-> 1]
    /\ receipt = 2
    /\ config_mode = "auto"
    /\ rollback_note = NoNote
    /\ blocked = {}
    /\ lock = "none"
    /\ bg_state = "idle"
    /\ bg_target = 0
    /\ bg_was_blocked = FALSE
    /\ cli_op = "none"
    /\ cli_step = "none"
    /\ cli_target = 0
    /\ daemon = [ver |-> 2, gen |-> 1]
    /\ mission_held = FALSE
    /\ wait_quiet = FALSE
    /\ mission_phase = "idle"
    /\ landing_busy = FALSE
    /\ paused_releases = {}
    /\ restarted_with_job = FALSE
    /\ auto_violated = FALSE
    /\ last_switch_kind = "none"

-----------------------------------------------------------------------------
(* Endpoint withdrawal *)

\* The update service withdraws one release (bounded to one withdrawal so
\* recovery paths stay reachable without exploding the state space).
WithdrawRelease(v) ==
    /\ v \in {2, 3}
    /\ blocked = {}
    /\ blocked' = {v}
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

-----------------------------------------------------------------------------
(* Background Auto-Update (`vapor_update::background_check` / `install_release`) *)

\* Background check runs before taking `.update.lock`. It sees `auto` mode and
\* fetches a verified manifest for an unblocked newer release `v`.
BgStartAuto(v) ==
    /\ bg_state = "idle"
    /\ v \in Versions
    /\ IF Flaw = "reinstall_paused"
       THEN TRUE
       ELSE config_mode = "auto" /\ current = daemon
    /\ IF Flaw = "allow_downgrade"
       THEN v # current.ver
       ELSE v > current.ver
    /\ IF Flaw = "install_blocked" THEN TRUE ELSE v \notin blocked
    /\ bg_state' = "fetched"
    /\ bg_target' = v
    /\ bg_was_blocked' = (v \in blocked)
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        lock, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Acquire `.update.lock`, re-check version ordering, blocked list, and
\* `confirm_auto`, and stage a fresh release folder.
BgStage ==
    /\ bg_state = "fetched"
    /\ lock = "none"
    /\ kept[bg_target] < MaxGen
    /\ IF Flaw = "allow_downgrade" THEN TRUE ELSE bg_target > current.ver
    /\ IF Flaw = "install_blocked" THEN TRUE ELSE ~bg_was_blocked
    /\ IF Flaw = "reinstall_paused"
       THEN TRUE
       ELSE config_mode = "auto" /\ current.ver = daemon.ver
    /\ lock' = "bg"
    /\ kept' = [kept EXCEPT ![bg_target] = @ + 1]
    /\ bg_state' = "staged"
    /\ UNCHANGED <<
        current, receipt, config_mode, rollback_note, blocked,
        bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Background auto-update re-check fails (e.g., manual rollback paused mode,
\* version became blocked, or a newer install won the lock); abort without activating.
BgAbort ==
    /\ bg_state \in {"fetched", "staged"}
    /\ bg_state' = "idle"
    /\ bg_target' = 0
    /\ bg_was_blocked' = FALSE
    /\ lock' = IF lock = "bg" THEN "none" ELSE lock
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Re-check `confirm_auto` before atomic `current` symlink switch.
BgActivate ==
    /\ bg_state = "staged"
    /\ lock = "bg"
    /\ IF Flaw = "reinstall_paused"
       THEN TRUE
       ELSE config_mode = "auto" /\ current.ver = daemon.ver
    /\ current' = [ver |-> bg_target, gen |-> kept[bg_target]]
    /\ bg_state' = "activated"
    /\ last_switch_kind' = "upgrade"
    /\ auto_violated' = (auto_violated \/ (config_mode # "auto") \/ bg_was_blocked)
    /\ UNCHANGED <<
        kept, receipt, config_mode, rollback_note, blocked,
        lock, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job
       >>

\* Write `install.json` and release `.update.lock`.
BgWriteReceipt ==
    /\ bg_state = "activated"
    /\ lock = "bg"
    /\ receipt' = current.ver
    /\ lock' = "none"
    /\ bg_state' = "idle"
    /\ bg_target' = 0
    /\ bg_was_blocked' = FALSE
    /\ UNCHANGED <<
        kept, current, config_mode, rollback_note, blocked,
        cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Crash of background updater while holding `.update.lock` (between stage and
\* activate, or between activate and writing `install.json`). OS drops flock.
BgCrash ==
    /\ lock = "bg"
    /\ lock' = "none"
    /\ bg_state' = "idle"
    /\ bg_target' = 0
    /\ bg_was_blocked' = FALSE
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

-----------------------------------------------------------------------------
(* Manual Update (`vapor update` / `vapor update --version v`) *)

ManualInstallStart(v) ==
    /\ lock = "none"
    /\ cli_op = "none"
    /\ v \in Versions
    /\ v \notin blocked
    /\ IF Flaw = "allow_downgrade" THEN v # current.ver ELSE v > current.ver
    /\ kept[v] < MaxGen
    /\ lock' = "cli"
    /\ cli_op' = "install"
    /\ cli_step' = "staged"
    /\ cli_target' = v
    /\ kept' = [kept EXCEPT ![v] = @ + 1]
    /\ UNCHANGED <<
        current, receipt, config_mode, rollback_note, blocked,
        bg_state, bg_target, bg_was_blocked,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

ManualInstallActivate ==
    /\ lock = "cli"
    /\ cli_op = "install"
    /\ cli_step = "staged"
    /\ current' = [ver |-> cli_target, gen |-> kept[cli_target]]
    /\ cli_step' = "activated"
    /\ last_switch_kind' = "upgrade"
    /\ UNCHANGED <<
        kept, receipt, config_mode, rollback_note, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated
       >>

ManualInstallReceipt ==
    /\ lock = "cli"
    /\ cli_op = "install"
    /\ cli_step = "activated"
    /\ receipt' = cli_target
    /\ lock' = "none"
    /\ cli_op' = "none"
    /\ cli_step' = "none"
    /\ cli_target' = 0
    /\ UNCHANGED <<
        kept, current, config_mode, rollback_note, blocked,
        bg_state, bg_target, bg_was_blocked,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

-----------------------------------------------------------------------------
(* Manual Rollback (`vapor update --rollback`) with 4-step filesystem protocol *)

\* Step 1: Take `.update.lock`, select `RollbackTarget`, and write `rollback.json`.
\* On a second rollback (`config_mode = "notify"` with an existing `rollback_note`),
\* record `paused_folder = current` so a crash before switching `current` does not
\* let startup `resume` unpause the first rolled-back release.
ManualRollbackStart ==
    /\ lock = "none"
    /\ cli_op = "none"
    /\ HasRollbackTarget(current.ver)
    /\ LET to == RollbackTarget(current.ver) IN
        /\ lock' = "cli"
        /\ cli_op' = "manual_rollback"
        /\ cli_target' = to
        /\ IF config_mode = "auto"
           THEN /\ rollback_note' = [present |-> TRUE, to |-> to,
                                     paused_ver |-> 0, paused_gen |-> 0]
                /\ cli_step' = "wrote_note"
           ELSE IF config_mode = "notify" /\ rollback_note.present
           THEN /\ rollback_note' =
                    IF Flaw = "drop_paused_folder"
                    THEN [present |-> TRUE, to |-> to,
                          paused_ver |-> 0, paused_gen |-> 0]
                    ELSE [present |-> TRUE, to |-> to,
                          paused_ver |-> current.ver, paused_gen |-> current.gen]
                /\ cli_step' = "paused_config"
           ELSE /\ UNCHANGED rollback_note
                /\ cli_step' = "paused_config"
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, blocked,
        bg_state, bg_target, bg_was_blocked,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Step 2: Atomically edit `config.toml` from `auto` to `notify`.
ManualRollbackWriteConfig ==
    /\ lock = "cli"
    /\ cli_op = "manual_rollback"
    /\ cli_step = "wrote_note"
    /\ config_mode' = "notify"
    /\ cli_step' = "paused_config"
    /\ UNCHANGED <<
        kept, current, receipt, rollback_note, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Step 3: Atomically swap `current` symlink to the older kept release.
ManualRollbackActivate ==
    /\ lock = "cli"
    /\ cli_op = "manual_rollback"
    /\ cli_step = "paused_config"
    /\ LET next == [ver |-> cli_target, gen |-> kept[cli_target]] IN
        /\ current' = next
        /\ paused_releases' =
            IF rollback_note.present THEN paused_releases \cup {next} ELSE paused_releases
    /\ cli_step' = "activated"
    /\ last_switch_kind' = "manual_rollback"
    /\ UNCHANGED <<
        kept, receipt, config_mode, rollback_note, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        restarted_with_job, auto_violated
       >>

\* Step 4: Atomically write `install.json` and release `.update.lock`.
ManualRollbackReceipt ==
    /\ lock = "cli"
    /\ cli_op = "manual_rollback"
    /\ cli_step = "activated"
    /\ receipt' = cli_target
    /\ lock' = "none"
    /\ cli_op' = "none"
    /\ cli_step' = "none"
    /\ cli_target' = 0
    /\ UNCHANGED <<
        kept, current, config_mode, rollback_note, blocked,
        bg_state, bg_target, bg_was_blocked,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

-----------------------------------------------------------------------------
(* Automatic Withdrawn-Release Rollback (`Rollback::Automatic`) *)

\* When `current.ver` is withdrawn and `config_mode = "auto"`, roll back to the
\* newest kept unblocked older release while keeping `config_mode = "auto"`.
WithdrawnRollbackStart ==
    /\ lock = "none"
    /\ cli_op = "none"
    /\ config_mode = "auto"
    /\ current.ver \in blocked
    /\ HasRollbackTarget(current.ver)
    /\ LET to == RollbackTarget(current.ver) IN
        /\ lock' = "cli"
        /\ cli_op' = "withdrawn_rollback"
        /\ cli_step' = "activated"
        /\ cli_target' = to
        /\ current' = [ver |-> to, gen |-> kept[to]]
        /\ last_switch_kind' = "withdrawn_rollback"
    /\ UNCHANGED <<
        kept, receipt, config_mode, rollback_note, blocked,
        bg_state, bg_target, bg_was_blocked,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated
       >>

WithdrawnRollbackReceipt ==
    /\ lock = "cli"
    /\ cli_op = "withdrawn_rollback"
    /\ cli_step = "activated"
    /\ receipt' = cli_target
    /\ lock' = "none"
    /\ cli_op' = "none"
    /\ cli_step' = "none"
    /\ cli_target' = 0
    /\ UNCHANGED <<
        kept, current, config_mode, rollback_note, blocked,
        bg_state, bg_target, bg_was_blocked,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Crash injection between ANY two CLI / rollback filesystem steps.
\* The OS releases `.update.lock`; all completed atomic writes stay on disk.
CliCrash ==
    /\ lock = "cli"
    /\ lock' = "none"
    /\ cli_op' = "none"
    /\ cli_step' = "none"
    /\ cli_target' = 0
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        bg_state, bg_target, bg_was_blocked,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

-----------------------------------------------------------------------------
(* Startup Rollback Resume (`rollback::resume` in `Context::discover`) *)

\* When `vapord` runs on `current` with a `rollback.json` whose target `to` is
\* older than `daemon.ver` and whose `paused_folder` is not `current`, restore
\* `config.toml` back to `auto` and remove `rollback.json`.
DaemonResume ==
    /\ lock = "none"
    /\ daemon = current
    /\ rollback_note.present
    /\ ~(rollback_note.paused_ver = current.ver /\ rollback_note.paused_gen = current.gen)
    /\ daemon.ver > rollback_note.to
    /\ config_mode' = IF config_mode = "notify" THEN "auto" ELSE config_mode
    /\ rollback_note' = NoNote
    /\ paused_releases' = IF current \in paused_releases THEN paused_releases ELSE {}
    /\ UNCHANGED <<
        kept, current, receipt, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase, landing_busy,
        restarted_with_job, auto_violated, last_switch_kind
       >>

-----------------------------------------------------------------------------
(* Mission Manager Turns, PR Landings, and Daemon Drain/Restart *)

\* `Desk::look` checks `held() == FALSE` and commits to starting a manager turn
\* before reaching `usage::note_turns(1)` in the same synchronous lock block.
MissionCheckHold ==
    /\ mission_phase = "idle"
    /\ ~mission_held
    /\ mission_phase' = "starting"
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* `Desk::look` calls `usage::note_turns(1)` at the end of its lock block.
MissionPublishTurn ==
    /\ mission_phase = "starting"
    /\ mission_phase' = "thinking"
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Active mission manager turn finishes and reports 0 turns.
MissionFinishTurn ==
    /\ mission_phase = "thinking"
    /\ mission_phase' = "idle"
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, landing_busy,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* A PR landing step acquires `LandingNotes::hold` (`in_progress() > 0`).
LandingStart ==
    /\ ~landing_busy
    /\ landing_busy' = TRUE
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* Active PR landing step drops its `Busy` guard (`in_progress() == 0`).
LandingFinish ==
    /\ landing_busy
    /\ landing_busy' = FALSE
    /\ UNCHANGED <<
        kept, current, receipt, config_mode, rollback_note, blocked,
        lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
        daemon, mission_held, wait_quiet, mission_phase,
        paused_releases, restarted_with_job, auto_violated, last_switch_kind
       >>

\* One 15-second tick of `vapord/src/update.rs::spawn` (`Wait::over`).
\* Because `MissionCheckHold -> MissionPublishTurn` is a single synchronous lock
\* block while ticks are 15 seconds apart, at most one tick can interleave while
\* `mission_phase = "starting"`: a second tick (`wait_quiet = TRUE`) only fires
\* after the synchronous block publishes `note_turns(1)`.
DaemonTick ==
    /\ Pending \/ mission_held \/ wait_quiet
    /\ ~(wait_quiet /\ mission_phase = "starting")
    /\ LET quiet == Pending /\ (Flaw = "interrupt_job" \/ ~VisibleJobs)
           restart_now ==
               IF Flaw = "single_tick"
               THEN quiet
               ELSE wait_quiet /\ quiet
       IN
        IF restart_now
        THEN \* The process runs `current` next, or its supervisor starts it.
             /\ daemon' = current
             /\ mission_held' = FALSE
             /\ wait_quiet' = FALSE
             /\ mission_phase' = "idle"
             /\ landing_busy' = FALSE
             /\ restarted_with_job' = (restarted_with_job \/ AnyJobActive)
             \* Background check belongs to the old process; new daemon starts idle.
             /\ bg_state' = "idle"
             /\ bg_target' = 0
             /\ bg_was_blocked' = FALSE
             /\ lock' = IF lock = "bg" THEN "none" ELSE lock
             /\ UNCHANGED <<
                 kept, current, receipt, config_mode, rollback_note, blocked,
                 cli_op, cli_step, cli_target, paused_releases, auto_violated,
                 last_switch_kind
                >>
        ELSE /\ mission_held' = Pending
             /\ wait_quiet' = quiet
             /\ UNCHANGED <<
                 kept, current, receipt, config_mode, rollback_note, blocked,
                 lock, bg_state, bg_target, bg_was_blocked, cli_op, cli_step, cli_target,
                 daemon, mission_phase, landing_busy,
                 paused_releases, restarted_with_job, auto_violated, last_switch_kind
                >>

-----------------------------------------------------------------------------
(* Next-state relation and Specification *)

Next ==
    \/ \E v \in {2, 3} : WithdrawRelease(v)
    \/ \E v \in Versions : BgStartAuto(v)
    \/ BgStage
    \/ BgAbort
    \/ BgActivate
    \/ BgWriteReceipt
    \/ BgCrash
    \/ \E v \in Versions : ManualInstallStart(v)
    \/ ManualInstallActivate
    \/ ManualInstallReceipt
    \/ ManualRollbackStart
    \/ ManualRollbackWriteConfig
    \/ ManualRollbackActivate
    \/ ManualRollbackReceipt
    \/ WithdrawnRollbackStart
    \/ WithdrawnRollbackReceipt
    \/ CliCrash
    \/ DaemonResume
    \/ MissionCheckHold
    \/ MissionPublishTurn
    \/ MissionFinishTurn
    \/ LandingStart
    \/ LandingFinish
    \/ DaemonTick

Spec ==
    Init /\ [][Next]_vars
         /\ WF_vars(MissionPublishTurn)
         /\ WF_vars(MissionFinishTurn)
         /\ WF_vars(LandingFinish)
         /\ WF_vars(DaemonTick)

-----------------------------------------------------------------------------
(* Safety Invariants and Temporal Properties *)

TypeOK ==
    /\ kept \in [Versions -> 0..MaxGen]
    /\ current \in Folders
    /\ receipt \in Versions
    /\ config_mode \in Modes
    /\ rollback_note \in NoteRecords
    /\ blocked \subseteq Versions
    /\ lock \in Locks
    /\ bg_state \in BgStates
    /\ bg_target \in 0..MaxVersion
    /\ bg_was_blocked \in BOOLEAN
    /\ cli_op \in CliOps
    /\ cli_step \in CliSteps
    /\ cli_target \in 0..MaxVersion
    /\ daemon \in Folders
    /\ mission_held \in BOOLEAN
    /\ wait_quiet \in BOOLEAN
    /\ mission_phase \in MissionPhases
    /\ landing_busy \in BOOLEAN
    /\ paused_releases \subseteq Folders
    /\ restarted_with_job \in BOOLEAN
    /\ auto_violated \in BOOLEAN
    /\ last_switch_kind \in SwitchKinds

\* 1. No daemon restart interrupts an active mission manager turn or PR landing step.
NoRestartInterruptsJob == ~restarted_with_job

\* 2. No downgrade occurs outside an explicit manual or withdrawn-release rollback.
NoUnexpectedDowngrade ==
    [][ (current'.ver < current.ver) =>
        (last_switch_kind' \in {"manual_rollback", "withdrawn_rollback"}) ]_vars

\* 3. Auto-update never reinstalls a paused (rolled-back) or withdrawn release.
AutoRespectsPauseAndBlocked == ~auto_violated

\* 4. Crash between any two install/rollback filesystem steps preserves
\*    a valid `current` symlink and never loses a rollback pause.
SymlinkAlwaysValid ==
    /\ current.gen >= 1
    /\ kept[current.ver] >= current.gen

PausePreservedOnCrash ==
    (current \in paused_releases) => (config_mode # "auto")

\* 5. Liveness: when a release stays installed on disk and no new PR landings
\*    keep arriving forever, active jobs drain under fair ticks and the daemon
\*    eventually restarts into it.
EventuallyRestarts ==
    \A f \in Folders :
        (<>[](current = f /\ ~landing_busy)) => <>[](daemon = f)

=============================================================================
