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

### 5. Sync and devices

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

When `CI=true`, `specs/check.sh` downloads `tla2tools.jar` v1.8.0, verifies its SHA-256 on every run, runs `validate_trace.py --self-test`, and model-checks every configuration it lists. CI splits it in jobs: `TLA_SET=main` for every configuration but the heavy ones, and one job for each heavy set that `check.sh` lists (the chain with a relay that follows its rules, with puppets, and with a lying relay; the removal freeze, its kept store, and its lying relay; the recovery key's change with each relay). The `Formal (Tamarin ...)` jobs run `specs/tamarin/check.sh` when `specs/tamarin/` changes, one job each for `TAMARIN_SET=join`, `group`, `mutants`, and `recovery`.
