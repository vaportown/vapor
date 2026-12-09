# Vapor formal specifications (`specs/`)

This directory contains TLA+ formal specifications and a zero-dependency trace validator for Vapor's safety-critical protocols.

## Specifications

### 1. `InPlaceRotation.tla` (`InPlaceRotation.cfg`)
Verifies that rotating an agent to a backup subscription in the same terminal pane never kills a recovered session, drops queued prompts, or discards a replacement pane after you start typing. Models the PTY swap state machine (`RotationPhase`, `RotationInput`, `RotationEffect`, and `TraceEvent` in `crates/vapor-core/src/contracts.rs`).

- **Phases**: `running`, `looking_for_account`, `staging_replacement`, `awaiting_admission`, `confirming_original`, `swapping_in_place`, and `withdrawing`.
- **Safety invariants**:
  - `TypeOK`: all state variables stay within their typed domains.
  - `NoStaleOriginalStop`: the original child is never stopped if `transcript_advanced \/ quota_renewed \/ ~still_limited`.
  - `KeepTypedReplacement`: if the user typed into the replacement before commit or withdraw, the replacement is released as an independent session and never retired or killed.
  - `NoLostQueuedPrompts`: queued prompts are never dropped on commit or withdraw (`all_queued_ever = queued_prompts \cup delivered_prompts`).
  - `MonotonicSwapEpoch` and `MonotonicSwapEpochStep`: `swap_epoch` never decreases and increments by 1 only on swap commit.

### 2. `PoolLease.tla` (`PoolLease.cfg`)
Verifies that concurrent sessions across local and remote hosts never double-claim the same subscription lease or corrupt active session counts when leases expire. Models `vapord` lease coordination (`Lease`, `LeaseToken`, `AccountRecord`, `AccountReadiness`, and `ModelTier` in `crates/vapor-proto/src/lib.rs`) with monotonic fencing tokens, TTL expiry, and active session counters.

- **Safety invariants**:
  - `TypeOK`: all state variables and lease records stay within their typed domains.
  - `NoDoubleLease`: no two active leases share a fencing token or a session.
  - `FencingMonotonic` and `FencingMonotonicStep`: fencing tokens strictly increase, and stale tokens cannot mutate state.
  - `ActiveCountMatchesLeases`: `active_sessions` and `active_frontier_sessions` match the live lease set per harness.
  - `NonNegativeCounts`: counters are never negative, and `active_frontier_sessions <= active_sessions`.

### 3. Mission admission and recovery

Two controllers can admit, claim, launch, lose their volatile state, and restart. The owner may pause, resume, end or wake the Mission between any two steps. TLC checks that each admitted run launches at most once, only one run holds the active slot, a cancelled reservation never launches, and the balance records each reservation and measured pass exactly once. A crash immediately after a claim may leave that run waiting for external evidence. The model checks safety across that uncertainty.

The SQLite tests exercise these transitions with real connections in `mission_pause_concurrent_with_claim_respects_transaction_order` and `mission_competing_connections_claim_once_reopen_and_reconcile`. The model uses fixed fuel so that reservations and corrections have an exact conservation law. The `mission_*refund*` tests additionally exercise accrual, grants and savings caps. The packaged `mission-lifecycle` journey runs the daemon and wrapper.

### 4. `NotificationRecord.tla` (`NotificationRecord.cfg`)

Reports open or update notification records by key while surfaces answer, acknowledge, and resolve them in any order. TLC checks that a key names at most one unresolved record, that a record takes at most one answer, that an answer naming a version applies only to that version, and that a resolved record never changes. The `vapor-notify` property tests drive the same rules through the state machine, and the `vapor-store` tests through the table's unique index.

### 5. The mission actor (`MissionActorStep.tla`, `MissionActorSupervision.tla`, `MissionActorDecision.tla`, `MissionActorDefinition.tla`, `MissionActorMove.tla`)

A mission is a supervised actor: it takes one event from its mailbox at a time, commits a new state and the effects it asks for in one transaction, and the daemon carries out each effect and records its result. These models check the rules of that actor while its design is written, before the code exists. Each model has liar configurations (`*Mutant*.cfg`) that break one rule on purpose; `specs/check.sh` fails unless TLC reports the named invariant violated, so every invariant is shown to catch something.

`MissionActorStep.tla`: the step and the journal. The daemon can crash between any two durable writes, and a target can carry out a request it received before the crash. At restart, a request its target finished gives that result, a queued request is cancelled and recorded failed, and a request already claimed is recorded unknown with an outcome Decision. One external event, two effects per step, one retry per effect, two crashes.

- `OperationOnce`: no operation is carried out twice across crashes and retries, unless the person said it did not happen and was wrong.
- `IntentBeforeEffect`: nothing reaches a target before its row is durably started.
- `FailedIsFinal`: a failed result the daemon writes means the request was not carried out and can no longer be.
- `RetryOnlyAfterKnownFailure`: an unknown result never turns into a retry without the person.
- `EventsHandledOnce`, `StateIsJournal`, and `StepAllOrNothing`: every mailbox event is handled once and in order, the state after a restart is the state the journal implies, and a step's effects exist exactly when its state change does.
- Liars: effects written after the state, the snapshot written after the journal, the cursor written after the step, a request sent before its row is started, a restart that records failed for a request its target has not finished, and a rule that answers an outcome Decision with "it did not happen".

`MissionActorSupervision.tla`: a mission with a session and a child mission that has its own session, under the daemon as root. Exits, stalls, and sessions lost at a daemon restart arrive as entries; a transient session restarts within its limit while fuel lasts. Ending a mission stops its children and waits; a child that has not exited when the wait times out is handed to the root.

- `OneParent`, `NoOrphan`, `OneLiveGeneration`, `RestartBound`, `NoStartWhileEnding`, and `ExitOnce`.
- Liars: a lost session restarted while its process may be running, a restart while the parent is ending, a parent that ends without handing over its children, a lost session recorded exited at once, and no restart limit.

`MissionActorDecision.tla`: one Decision through the stages rules, program, manager, and person, with late answers from stages that timed out, a person answering from two surfaces, a deadline, and the asking mission ending at any moment.

- `AnsweredOnce`, `StageOrder`, `PersonOnlyChoices`, `WithdrawnNeverApplies`, and `AskerToldOnce`.
- Liars: an answer written without checking that the Decision is open, a late answer from a stage it left, an ended asker whose Decision stays open, and a rule that chooses a choice only the person may make.

`MissionActorDefinition.tla`: a mission pinned to one version of its definition, with a child mission and the global definition. A definition is modelled by the parts that carry authority: its grants (a set) and its evolve setting. The person writes versions for any owner and answers Decisions; a mission's agent changes its own definition, applied at the next step boundary under `self` when it passes the checks, and a Decision for the person under `ask` or when a check fails. An `apply` answer is checked again against the mission's pinned version. Two grants, three changes.

- `SelfChangeNarrows`: the grants a mission holds never grow and its evolve setting never changes by an agent's act, no agent changes another mission or the global definition, and no answer applies grants its Decision did not list.
- `ChildWithinParent`: a child mission's grants are always contained in its parent's.
- `StepUnderPin`: every step commits under the version it started with.
- Liars: a grant check against the head instead of the pinned version, an `apply` that is not checked again, an agent's revert that skips the checks, no owner check, a child's grants stored instead of met with its parent's, and a pin that moves during a step.

`MissionActorMove.tla`: a session moved from its ephemeral mission to another mission, and moves racing. The router follows the event log behind its cursor and routes each event about the session by the stay that covered it; the old mission hears that the session left when the router reaches the move's own event; a move fails the old parent's planned effects on the session and moves its fuel reservation. Three events, two moves, two fuel units.

- `OneParent`, `EventsToOneMailbox` (every event about the session reaches exactly one mailbox, and none is dropped by an old mission that ended), `ActsOnlyAsParent`, and `FuelOnce`.
- Liars: the move writing "left" to the old mailbox ahead of earlier events, a move without the parent check, the old parent's planned effects surviving the move, and the old reservation surviving the move.

## Running locally

### Trace validator
Run the built-in self-test suite (zero external dependencies, Python 3 only):
```bash
python3 specs/validate_trace.py --self-test
```

Validate one or more JSONL traces emitted by `vapor-core` or `vapor-sim`. Each file is checked from a fresh state, and the exit status is nonzero if any file fails:
```bash
python3 specs/validate_trace.py path/to/trace.jsonl [more.jsonl ...]
```

### Combined check script (trace validator and TLC)
```bash
bash specs/check.sh
```

To run TLC locally, install a Java runtime and place `tla2tools.jar` in `~/.local/share/tla2tools.jar` (or pass `TLA2TOOLS_JAR=/path/to/tla2tools.jar`):
```bash
mkdir -p ~/.local/share
curl -fsSL -o ~/.local/share/tla2tools.jar \
  https://github.com/tlaplus/tlaplus/releases/latest/download/tla2tools.jar
bash specs/check.sh
```

## Running in CI

When `CI=true` and `java` is installed in the CI runner, `specs/check.sh` downloads `tla2tools.jar` to `/tmp/tla2tools.jar`, runs `validate_trace.py --self-test`, and model-checks `InPlaceRotation.cfg`, `PoolLease.cfg`, `MissionPass.cfg`, `NotificationRecord.cfg`, and the mission actor's models with TLC, and checks that every liar configuration fails with the invariant it names.
