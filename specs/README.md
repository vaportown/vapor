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

A mission is a supervised actor: it takes one event from its mailbox at a time, commits a new state and the effects it asks for in one transaction, and the daemon carries out each effect and records its result. These models check the rules of that actor while its design is written, before the code exists.

Each model has liar configurations (`*Mutant*.cfg`) that break one rule on purpose; `specs/check.sh` fails unless TLC reports the invariant the liar names. Every invariant below has at least one liar, so each is shown to catch something. `TypeOK` in each model is a type check and has none.

`MissionActorStep.tla`: the step and the journal. The daemon can crash between any two durable writes, and a target can carry out a request it received before the crash. At restart, a request its target finished gives that result, a queued request is cancelled and recorded failed, and a request already claimed is recorded unknown with an outcome Decision. A target carries out each claimed request once. One external event, two effects per step, one retry per effect, two crashes.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `OperationOnce` | No operation is carried out twice across crashes and retries, unless the person said it did not happen and was wrong | restart records failed for a request its target has not finished; a rule answers "it did not happen" |
| `IntentBeforeEffect` | Nothing reaches a target before its row is durably started | a request sent before its row is started |
| `FailedIsFinal` | A failed result the daemon writes means the request was not carried out and can no longer be | the queued request is not cancelled when failed is written |
| `RetryOnlyAfterKnownFailure` | An unknown result never turns into a retry without the person | a step retries on an unknown result |
| `DecisionOnlyForUnknown` | An outcome Decision is open only while its effect is unknown | an answer leaves its Decision open |
| `EventsHandledOnce` | Every mailbox event is handled once and in order | the cursor written after the step |
| `StateIsJournal` | The state after a restart is the state the journal implies | the snapshot written after the journal |
| `StepAllOrNothing` | A step's effects exist exactly when its state change does | the effects written after the state |

`MissionActorSupervision.tla`: a mission with a session and a child mission that has its own session, under the daemon as root. Exits, stalls, and sessions lost at a daemon restart arrive as entries. A start, first or restart, is planned by the parent's step and carried out later by the executor, so the parent can begin to end in between: beginning the end fails planned starts, and the executor checks that the parent is active. A lost session is restarted only when its old process is observed gone (the process ended, or its wrapper acknowledged the stop); fencing the old generation does not count. The model treats "observed gone" as exact. Two sessions, a restart limit of one, three units of fuel.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `NoOrphan` | No child is left under an ended parent | a parent ends without handing its children to the root; a lost session recorded exited at once |
| `OneLiveGeneration` | A session never runs as two processes at once | a restart once the old generation is fenced |
| `RestartBound` | Restarts stay within the limit and fuel is never overdrawn | no restart limit; no fuel check |
| `NoStartWhileEnding` | No session is started or restarted once its parent has begun to end | a restart planned while ending; a first start planned while ending; a start planned before the end and carried out after it |
| `ExitOnce` | Each exit or loss is delivered once per generation | a generation reported lost twice |

`MissionActorDecision.tla`: one Decision through the stages rules, program, manager, and person, with late answers from stages that timed out, a person answering from two surfaces, a deadline, and the asking mission ending at any moment.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `AnsweredOnce` | Answered at most once, its consequence carried out once | an answer written without checking that the Decision is open |
| `StageOrder` | No answer from a stage the Decision has left | a late answer from a stage that timed out |
| `PersonOnlyChoices` | Only the person makes a person-only choice; the deadline makes only a safe one | a rule makes a person-only choice |
| `WithdrawnNeverApplies` | A withdrawn Decision never applies an answer | an ended asker whose Decision stays open |
| `AskerToldOnce` | The asker hears one outcome | the deadline fires on an answered Decision |

`MissionActorDefinition.tla`: a mission pinned to one version of its definition, with a child mission and the global definition. A definition is modelled by the parts that carry authority: its grants (a set) and its evolve setting. The person writes versions for any owner and answers Decisions. A mission's agent changes its own definition: under `self`, a change that passes the checks applies at the next step boundary; under `ask`, or when a check fails, it becomes a Decision for the person. An `apply` answer runs every check again against the pinned version, and a person's change waiting for the boundary is never displaced by an agent's. Two grants, three changes.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `SelfChangeNarrows` | An agent's act never adds a grant a mission holds or changes its evolve setting, never reaches another mission or the global definition, no answer applies a change its Decision did not list, and a person's queued change is the one that takes effect | a grant check against the head instead of the pinned version; `apply` not checked again; `apply` that checks grants but not the evolve setting; an agent's revert that skips the checks; no owner check; an agent's change displacing a person's |
| `ChildWithinParent` | A child mission's grants are contained in its parent's | a child's grants stored when it starts instead of met with its parent's |
| `StepUnderPin` | Every step commits under the version it started with | a pin that moves during a step |

A child's grants are the meet of its own version with its parent's at every use, so a check at save time against the parent is not represented: an agent's change to a child checked only against the child's own pin cannot widen what the child holds here.

`MissionActorMove.tla`: a session moved from its ephemeral mission to kept missions, with moves racing. The router follows the event log behind its cursor and routes each event about the session by the stay that covered it; the old mission hears that the session left when the router reaches the move's own event. A move fails the old parent's planned effects on the session and moves the session's fuel reservation (an ephemeral mission holds none); the executor checks, when it starts an effect, that the mission is the session's parent at that moment. Three events, two moves, two fuel units.

| Invariant | What it says | Liars |
| --- | --- | --- |
| `OneParent` | One open stay at every moment, naming the parent | a move without the parent check |
| `EventsToOneMailbox` | Every event about the session reaches exactly one mailbox, and none is dropped by an old mission that ended | "left" written to the old mailbox ahead of earlier events |
| `ActsOnlyAsParent` | An effect on the session is carried out only by its parent at that moment | no parent check when an effect starts; planned effects surviving the move with no parent check |
| `FuelOnce` | At most one mission holds a reservation for the session, and each unit is charged once | the old reservation surviving a move between kept missions |

Not modelled: liveness (every entry eventually consumed), mailbox lanes and bounds, keeping a session as a mission (it changes no parent), and the program's confinement.

### 6. Sync and devices

`SyncMerge.tla`, `ClockSkew.tla`, `ClockRepair.tla`, `OwnRecord.tla`, `Removal.tla`, `GroupChain.tla`, and `GroupRecovery.tla` model the sync merge, clock skew and its repair, a host's own record, the removal freeze and re-judging, the device group as a chain with its re-founding, and the change of a lost recovery key that waits. `tamarin/join.spthy`, `tamarin/group.spthy`, and `tamarin/recovery.spthy` prove the device join, the group's removal and epoch, and the recovery key's change and proof session against a relay that controls the network. Configurations marked `Expected to fail` are counterexamples, mutants, and witnesses that must fail. See [`sync-models.md`](sync-models.md).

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

To run TLC locally, install a Java runtime and place `tla2tools.jar` v1.8.0 in `~/.local/share/tla2tools.jar` (or pass `TLA2TOOLS_JAR=/path/to/tla2tools.jar`):
```bash
mkdir -p ~/.local/share
curl -fsSL -o ~/.local/share/tla2tools.jar \
  https://github.com/tlaplus/tlaplus/releases/download/v1.8.0/tla2tools.jar
bash specs/check.sh
```

## Running in CI

When `CI=true`, `specs/check.sh` downloads `tla2tools.jar` v1.8.0, verifies its SHA-256 on every run, runs `validate_trace.py --self-test`, and model-checks every configuration it lists, the mission actor's models included, and checks that every liar configuration fails with the invariant it names. CI splits it in jobs: `TLA_SET=main` for every configuration but the heavy ones, and one job for each heavy set that `check.sh` lists (the chain with a relay that follows its rules, with puppets, and with a lying relay; the removal freeze, its kept store, and its lying relay; the recovery key's change with each relay). The `Formal (Tamarin ...)` jobs run `specs/tamarin/check.sh` when `specs/tamarin/` changes, one job each for `TAMARIN_SET=join`, `group`, `mutants`, and `recovery`.
