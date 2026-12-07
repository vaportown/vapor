# Mission delivery plan and evidence

Missions give a project a standing brief, one execution host, and a record of what happened between visits. Owners can start from a project or session and steer the same Mission from the CLI, terminal workspace, or native client. [Owner guide](missions.md)

## Design decisions

- **Authority.** The host stores each request ID and conditional revision. It verifies the project before admission and captures the brief for that pass. Paired clients send commands to the host. Each local wrapper can checkpoint only its own run.
- **Lifetime.** One Mission can pursue many goals. A checkpoint chooses a manual, timed, interval, named-event, or exact Forum-question wake. Competing wake reasons coalesce. End is an owner command.
- **Recovery.** Reservation, launch claim, and process exit are distinct states. The host writes the claim and initial task row together before invoking Rex. Missing Rex leaves a reservation retryable. An uncertain acknowledgement keeps the launch claim until the host has process evidence. Pause refunds an unclaimed reservation. A claimed pass can checkpoint and finish.
- **Fuel.** The host accrues allowance up to the savings cap and reserves the estimate before launch. Trail prices correlated native sessions and workers. Provisional settlement keeps its estimate. A late price takes effect at the original settlement time, preserving subsequent caps, grants, and reservations. Shares divide a daily rate. Spare capacity additionally requires a matching account, a reference price, and a usable quota forecast.
- **Routing.** The host stores editable family preferences for taste, complex, and routine work. It resolves the account's available model IDs, requests the highest supported effort, and records requested and observed models separately. Model selection and workspace permissions have separate authority.
- **Forum.** Decisions, claims, and answers belong to the project. A question wake names one project question and survives beyond the recent-question display limit. Claim updates and release check the local holder and fence. Disconnected peers can make competing initial claims until their records converge.

## Phase status at the December 6 integration checkpoint

| Phase | Work owner | Evidence at integration | Remaining release gate |
| --- | --- | --- | --- |
| 1. Shared contract | Core integration | Typed host commands, immutable run identity, old optional-field decoding, and separate owners for policy, account enrollment, and process execution | Workspace-wide validation on the integrated candidate |
| 2. Forum and ledger | Store and runtime | All 45 store tests passed, including duplicate commands, raced claims, exact question wakes, SQLite reopen, delayed prices in both orders, and cross-project claim rejection | Independent review and required core checks |
| 3. Execution and receipts | Runtime and Trail | The 0.7.0 CLI and daemon completed the packaged lifecycle journey with verified Trail 0.1.3. Three passes settled after restart, pause, a Forum answer, and a named event. A fourth used calibrated spare capacity. | Release archive checks on the final build for each executable target |
| 4. Routing | Providers | 100 provider unit tests passed. A terminal fixture exercised ranked cross-provider handoff. Managed Codex discovery and launch verified the account and authority profile in a separate fixture. | Required core checks. A production account's current model access and quota require its own observations. |
| 5. Terminal, Mac, and iPhone | Client and integration | The terminal detail and recovery journey, the Mac `missions` journey, and the iPhone `ios-cloud-state-recovery` journey passed with synthetic data. Native wire and recovery tests covered a lost grant response, scope preservation, and pagination. | Pin the released core SDK, finish native review, publish the signed app, and verify install and update |
| 6. Product and documentation | Editorial and integration | Core owner guide and README, site Mission and Forum pages, and standalone Forum documentation updated. Local relay integration covered authenticated Mission controls, exact questions, and paged history. | Production site deployment, link checks, and public download readback |
| 7. Verification and delivery | Integration | Independent review produced regressions for premature dispatch, interval overflow, stale Forum edits, and late receipts. TLC checked 1,480 distinct states with two competing controllers. | Final core PR gates, remote merge, immutable release assets, and downstream publication and installation checks |

## Reproduce the runtime evidence

Build both binaries and stage the pinned public Trail release beside them. The journey runs a real daemon, CLI, and PTY wrapper in a temporary home. Rex, provider accounts, native transcripts, and usage meters are fixtures.

```sh
cargo build -p vapor -p vapord --bins
bash scripts/stage-trail.sh target/debug
python3 scripts/test-mission-lifecycle.py target/debug
```

The repository also registers the journey as `ra walk mission-lifecycle`. Its two cases verify these outcomes.

1. The restarted host retains the reservation. Account recovery launches the pass once. Pausing lets the first session finish. The second session receives the owner's exact Forum answer under its requested work class. A retried named event starts one third pass.
2. Recent calibrated measurements admit a spare-capacity pass and produce measured settlement. Stale readings, a distant reset, insufficient interactive reserve, and unpriced usage each defer work.

The verified 0.1.3 zipapp had SHA-256 `07b4a1f07d38e33227c454d8a9db96a381a7484abfc738a7bfb5f9d7ceffbc79`. The release workflow reruns the journey against extracted binaries and their packaged companion. A successful fixture run establishes the package path and its behavior. Each production subscription supplies its own model and quota evidence.

## Storage and scheduling checks

The SQLite regression inserts 10,000 Mission records and gives one a deadline. It verifies that the query finds nothing one second before the deadline, finds the due row at the deadline, and uses the `mission_due` index. Another regression places a live session behind nine overdue estimated receipts. The live session appears first in the recovery batch. The supervisor runs at most two probes concurrently and backs off each unresolved receipt on its own schedule. [Store regressions](../crates/vapor-store/src/missions/tests.rs)

On a 10,000-row SQLite WAL database, 10,000 warm lookups using the production query took 1.50 microseconds at p99 with nothing due and 1.75 microseconds with one due row. Both query plans used the deadline index. These measurements cover the database lookup on one Apple silicon host.

The Mission model covers admission, competing launch claims, controller restart, cancellation before a worker starts, pause, end, and late measured settlement. TLC generated 8,869 states and exhausted 1,480 distinct states at depth 17 without an invariant violation. The model holds the allowance fixed. SQLite tests exercise refill, savings caps, and explicit grants. [Formal model and reproduction instructions](../specs/README.md)

## Delivery sequence

1. Run the core repository, format, Clippy, workspace-test, and applicable formal gates on the integrated candidate.
2. Review the pushed commit independently, queue the protected merge, and verify remote main.
3. Verify the immutable core release assets, installation, protocol version, and packaged journey before pinning dependents.
4. Publish the signed native update against the released SDK. Verify the installed app and update path. Check the deployed site, documentation, and public download links.

## Earlier milestones

On December 6, review identified a Rex launch before the durable task write, a dropped Forum dependency projection after sync, and linked questions outside the newest 100 rows. The integration added regressions for each. The standalone Forum documentation reached main at `13e592e`. Trail 0.1.2 introduced attributable Mission receipts, and 0.1.3 added the native model pricing checks used by the final fixture.
