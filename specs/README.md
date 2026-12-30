# Check the session and notification rules

Run the model checks from the repository root with Java and Python 3 installed. The first run downloads the pinned TLC package. The installer verifies its digest before use.

```sh
bash specs/check.sh
python3 -B specs/rotation-replay.py
```

[The runner](check.sh) checks each model and then runs configurations that must fail. It looks for the expected property and the steps that expose the fault. A crash or an unrelated counterexample fails the check.

## Switching at a limit

[InPlaceRotation](InPlaceRotation.tla) follows the original client and a replacement from admission through the last limit check. The safety run checks that queued prompts survive and that a replacement which received input becomes active or gets released with its input. Retiring that replacement must violate `KeepTypedReplacement`.

[The progress run](InPlaceRotationProgress.cfg) lets a failed slot be reused. With a finite set of candidates and a response to each enabled operation, the search must commit or withdraw. Letting the same failed candidate back in exposes a retry cycle. This gives no bound on elapsed time.

[The replay](rotation-replay.py) compares the model with the Rust transitions. Keep the inputs fixed when changing the implementation and report the first differing step.

## Taking and returning a login

[PoolLease](PoolLease.tla) tracks lease tokens, deadlines, and how many sessions hold each login. During a switch the caller can hold a serving lease and a staged one. Promotion must release the old destination. A lease that reaches its deadline must stop counting.

The witness configurations force TLC to find a renewal that extends a deadline and a promotion that changes the serving lease. The faulty configurations keep both leases or retain an expired one. See also the [Rust and Lean comparison](../crates/vapor-core/tests/lean_oracle.rs).

## Switching an exclusive host slot

[ExclusiveSlot](ExclusiveSlot.tla) models one host-exclusive provider slot (such as Antigravity) with three named local logins and a legacy unnamed alias. It tracks `Active`, `Parked`, and `Switching` slot states, active leases, the drain admission gate, sign-out and sign-in phases, and daemon restart recovery.

At most one named login can be `Active` at any time. Leases belong only to that `Active` owner, never to the legacy alias and never during `Switching`, and sign-out never runs while any lease is active. When an active login stays exhausted beside a ready standby, leases drain and fair switch steps activate a standby. An unowned slot recovers after a failed switch or mid-switch daemon restart. The four faulty configurations allow sign-out while leased, leak a lease to the legacy alias, admit leases onto an exhausted login during draining, or leave logins stuck in `Switching` across a restart.

## Answering a question once

[NotificationRecord](NotificationRecord.tla) interleaves reports, retries, answers, and resolution. A request ID belongs to one writer. An answer must match the record version it names, and a resolved record cannot change. The faulty configuration lets a second writer take the same request ID.

## Recovering a question

[QuestionRecovery](QuestionRecovery.tla) follows one session and one reader through a question, a replacement, and a withdrawal. The session can stop reporting after any step. A retry can claim work before the next report and finish after it. Storage can fail between the write and the read.

The screen must catch up if storage and the connection recover, stay available, and enabled work runs. No step requires a fresh report from the session. The faulty configurations drop a failed write, miss the wake after a failed read, or replay an old question. The missed wake must also produce a trace where the screen waits forever.

## Updating, rolling back, and restarting the daemon

[UpdateLifecycle](UpdateLifecycle.tla) interleaves background auto-updates, manual updates, manual and withdrawn-release rollbacks, crash injection between filesystem writes (`rollback.json`, `config.toml`, `current`, and `install.json`), and the daemon drain loop (`missions::hold` and two consecutive quiet ticks before the daemon starts `current` in its own place).

The model checks that no restart interrupts an active mission manager turn or pull request landing step, no downgrade occurs outside an explicit rollback, auto-update never reinstalls a paused or withdrawn release, every crash leaves `current` valid and preserves a rollback pause across a second rollback (`paused_folder`), and an installed release eventually triggers a restart once active jobs finish under fair ticks.

Six faulty configurations verify that TLC catches each regression: ignoring running jobs on restart, restarting after a single quiet tick when a manager turn starts as `pending` flips, omitting the newer-version check, skipping `confirm_auto` on a paused config, ignoring the withdrawn list, and dropping `paused_folder` before a crash on a second rollback.

## Delivering session inbox messages

[InboxDelivery](InboxDelivery.tla) models idempotent queuing by key, single-claim polling, claim-time supersession (`plan_inbox`), 2-minute claim expiry, wrapper pasting with echo confirmation and Enter submission, settlement, in-place rotation, and wrapper crashes across active dialog, approval prompt, and user draft guards.

No message is typed or submitted while a dialog, approval prompt, or user draft is active. Any queued message superseded by a newer message is settled untyped at claim time, and an unsettled claim survives a wrapper crash in the store until claim expiry returns it to the queue. Once an idle wrapper without rotation, dialogs, approval prompts, or user drafts stays up and fair actions run, every queued message settles. The faulty configurations bypass active UI guards before typing, skip claim-time supersession, drop claimed messages on crash, or disable claim expiry recovery.

## Recovering panes and starting sessions once

[SessionRecovery](SessionRecovery.tla) models three asynchronous actors (the daemon, the Rex server, and wrapper processes) through idempotent `NewSession.key` starts, `STARTING` and `CLOSING` timers, wrapper PID and birth ownership, `LOST_FACET` and legacy `retained_terminal` checkpoints, manual pane closure, automatic recovery retry limits, and daemon restarts.

The model checks that at most one live wrapper owns a session key and conversation (`SingleLiveOwner`), that PID recycling never binds an unrelated process as a wrapper (`WrapperOwnershipSound`), that manually closed or refused sessions never automatically resurrect (`NoResurrectClosedOrRefused`), and that automatic recoveries stay within `RecoveryLimit` (`BoundedRecoveries`). Once both the daemon and Rex stay up, enabled recovery and settlement steps must converge every session (`EventualConvergence`). The five faulty configurations skip receipt fencing, resurrect a closed or refused session, remove the recovery cap, re-adopt a recycled PID across daemon restart, or drop start settlement so a launching session hangs.

## Controlling session approvals

[SessionApproval](SessionApproval.tla) separates durable per-session policy from the wrapper's in-memory enrollment and PTY acknowledgment. It tracks process identity `(pid, birth)`, wrapper instance, permission limits, Claude's three-second `begin_hook` wait window, judge verdict arrival, daemon restarts, PID recycling, session rotation, and Rex recovery.

The safety run verifies fail-closed invariants: no approval executes on a stale revision, on a recycled PID or wrong process birth, on a restricted or stale enrollment, or on a Rex-recovered pane without explicit re-enablement, and disabling approvals immediately overrides any in-flight hook or verdict. [The progress run](SessionApprovalProgress.cfg) adds weak fairness on wrapper synchronization and the hook wait window to verify that waiting hooks always leave the wait window and that a disabled setting reaches and stays acknowledged at the PTY once transient faults stop.

The faulty configurations revive an in-flight verdict across an off-then-on revision toggle, leave approvals enabled across Rex recovery, ignore process birth on a recycled PID, or evict a stale enrollment from daemon memory so a later hook mistakes a restricted launch for an unregistered one.

## Keeping feed clients in sync

[HomeFeedSync](HomeFeedSync.tla) follows the daemon feed, its per-row live-line tracker, and a screen client across slow-reader coalescing, viewport look changes, midstream snapshots, malformed or gapped frames, disconnects, and wire format mismatches. Each connection must deliver a full snapshot before any delta applies, and an incompatible wire format (`426 UPGRADE_REQUIRED`) cannot leave a client connected.

When the link recovers and the wire format matches, fair reads and viewport updates must bring the client's `Home` state and visible live lines into equivalence with the daemon, including after two viewport looks coalesce back to the same row. The five faulty configurations accept a delta on reconnect without a fresh snapshot, accept a version gap, ignore look revisions when coalescing viewport updates, skip the format version check, or drop a coalesced daemon wake while a frame waits on the wire.

The checks cover the states reachable under the bounds in the configuration files. Use the Rust tests for parsing, storage, process failures, and interaction with Rex. The macOS tests compare banner retries with a reference rule across all orderings of two failures, their deadlines, replacement, withdrawal, one disconnect, and one change to and from a quiet view. They stop at submission to macOS.

## Retrying reports and confirming updates

[Telemetry](Telemetry.tla) checks four distinct events, arbitrary batch prefixes, a lost reply, and changes to the local preference during a request. A report chosen for delivery must belong to the current install. A delayed reply cannot remove a later report. Three faulty senders remove a batch before acknowledgment, reuse an identity after reset, or remove a prefix by length alone.

[UpdateTelemetry](UpdateTelemetry.tla) checks which installation can confirm a switch. The faulty cases accept a stale process, confirm twice, or carry an observation across a reset.

These finite models assume serialized local changes. They exclude disk faults, queue capacity, expiry, and availability of a server. A request in progress can finish after the person turns reporting off. Reusing the event UUID lets the destination recognize a retry. The models do not prove delivery or a count of unique people.
