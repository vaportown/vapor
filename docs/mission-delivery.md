# Mission delivery plan and evidence

Missions give a project a standing brief, one execution host, and a record of what happened between visits. Owners can start from a project or session and steer the same Mission from the CLI, terminal workspace, or native client. [Owner guide](missions.md)

## Design decisions

- **Authority.** The host stores each request ID and conditional revision. It verifies the project before admission and captures the brief for that pass. Paired clients send commands to the host. Each local wrapper can checkpoint only its own run.
- **Lifetime.** One Mission can pursue many goals. A checkpoint chooses a manual, timed, interval, named-event, or exact Forum-question wake. Competing wake reasons coalesce. End is an owner command.
- **Recovery.** Reservation, launch claim, and process exit are distinct states. The host writes the claim and initial task row together before invoking Rex. Missing Rex leaves a reservation retryable. An uncertain acknowledgement keeps the launch claim until the host has process evidence. Pause refunds an unclaimed reservation. A claimed pass can checkpoint and finish.
- **Fuel.** The host accrues allowance up to the savings cap and reserves the estimate before launch. Trail prices correlated native sessions and workers. Provisional settlement keeps its estimate. A late price takes effect at the original settlement time, preserving subsequent caps, grants, and reservations. Shares divide a daily rate. Spare capacity additionally requires a matching account, a reference price, and a usable quota forecast. The host rechecks the enrollment revisions and active lease after the forecast returns.
- **Routing.** The host stores editable family preferences for taste, complex, and routine work. It resolves the account's available model IDs, requests the highest supported effort, and records requested and observed models separately. Model selection and workspace permissions have separate authority.
- **Forum.** Decisions, claims, and answers belong to the project. A question wake names one project question and survives beyond the recent-question display limit. Claim updates and release check the local holder and fence. Disconnected peers can make competing initial claims until their records converge.

## Delivery and verification

The implementation followed four parallel tracks after the host command format and run identity were fixed. Each track joined at the same packaged user journey. [Core integration](https://github.com/vaportown/vapor/pull/76)

| Track | What the release verifies |
| --- | --- |
| Store and Forum | Reopening SQLite, competing commands, exact question wakeups, scoped claims, and out-of-order fuel receipts. |
| Execution and Trail | A daemon restart between reservation and launch, recovery when Rex becomes available, pause during a pass, a Forum answer, and a named event delivered twice. Trail measures the fourth pass against spare subscription capacity. |
| Providers and routing | A qualified model and account at launch, foreground terminal custody, ranked account handoff, and deferral when a payer changes or a session releases its lease during a capacity forecast. |
| Clients and relay | Terminal detail and recovery, repeated grant requests, per-host revisions, exact fuel amounts across the relay, and paginated Mission and pass history. The Mac and iPhone builds linked the published Apple SDK. |

The core and Trail releases provide the CLI, daemon, and metering companion. The three release archives each ran the Mission lifecycle and installation tests before publication. [Vapor 0.7.0](https://github.com/vaportown/vapor/releases/tag/v0.7.0) · [Trail 0.1.3](https://github.com/vaportown/vapor-trail/releases/tag/v0.1.3) · [Release checks](https://github.com/vaportown/vapor/actions/runs/47740549891)

Release-mode tests exercised starting a Mission, editing its brief, and granting fuel in the Mac client. The source-built iPhone companion could steer a paired host. After a lost reply, the client resent the original request ID and the host credited the grant once. The Apple client repository tracks integration and signed downloads. [Apple client changes](https://github.com/vaportown/vapor-mac/pull/49) · [Signed Mac releases](https://github.com/vaportown/vapor-mac/releases)

The public walkthrough lets you try a Mission that runs over its allowance. The guide covers refill timing and linking a pass to a Forum question. [Try the walkthrough](https://vapor.town/app#missions) · [Read the Mission guide](https://vapor.town/docs/missions) · [Forum documentation](https://github.com/vaportown/vapor-forum#readme)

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

On a 10,000-row SQLite WAL database, 10,000 warm lookups using the production query took 1.50 microseconds at p99 with nothing due and 1.75 microseconds with one due row. Both query plans used the deadline index. These measurements cover the database lookup on one Apple silicon host. With 10,000 quiet Missions, the integrated daemon used 10 ms of CPU over a five-second idle sample and served a 64-Mission page in 0.92 ms at p95 across 25 requests. Its resident memory at the end of the sample was 7,248 KiB.

A Release-mode Mac window with 100 rows scrolled 2,032 points over 241 frame intervals on a 120 Hz display. The median interval was 8.333 ms and p95 was 8.358 ms. No interval exceeded 12.5 ms in that run.

Linux CI timed the warm workspace tests at 6.43 seconds on the 0.7.0 release commit, down from 7.67 seconds on 0.6.7. The suite passed its 10-second limit and exceeded its 4-second target. The timed step excludes compilation and documentation tests. [0.6.7 timing](https://github.com/vaportown/vapor/actions/runs/47737943182) · [0.7.0 timing](https://github.com/vaportown/vapor/actions/runs/47740517417)

The Mission model covers admission, competing launch claims, controller restart, cancellation before a worker starts, pause, end, and late measured settlement. TLC generated 8,869 states and exhausted 1,480 distinct states at depth 17 without an invariant violation. The model holds the allowance fixed. SQLite tests exercise refill, savings caps, and explicit grants. [Formal model and reproduction instructions](../specs/README.md)

## Runtime distribution

The archive contains one native runtime under the names `vapor` and `vapord`. Either file can be copied and run under its public name. Cargo builds each command independently for source installations. The package keeps the plugin host in a separate executable and process. The CLI and daemon keep their own entry points, process lifetimes, and panic handling.

CI measures the released files on disk. On Linux x86-64 the full runtime has a 7 MiB limit. All native executables together have a 13 MiB limit, below the 13,863,704 bytes shipped for Linux x86-64 in 0.6.6. CI also builds each role independently with the same toolchain and settings. The macOS and Linux ARM64 archives have separate caps, including the SQLite library bundled with the musl build. Each role pays its standalone size less half of the bytes saved by linking them together. The CLI share must fit 3.5 MiB and the daemon share must fit 4 MiB. Separate checks measure startup time and peak resident memory from each public name. [Footprint measurement](../scripts/runtime-sizes.py) · [Startup and health checks](../scripts/test-runtime-footprint.py)

The installer stages the verified release on the destination filesystem, takes a kernel lock on the destination directory, and replaces each public path by rename. Both names point to the same inode on disk. A running process keeps its original inode and lease. A failed rename or handled interruption restores the previously published paths under the lock. After a power loss, rerunning the installer reinstates the complete release.

The published 0.6.7 and 0.7.0 Mac archives were exercised on the same disposable project. The older daemon created a Forum thread, a reply, and an account lease. The newer daemon read them and created a manual Mission. Starting 0.6.7 and then 0.7.0 again preserved the thread, lease, and Mission. Repeating the original create request returned its recorded result.

| Published native executables | Vapor 0.6.7 | Vapor 0.7.0 |
| --- | ---: | ---: |
| Apple silicon Mac | 10,653,728 bytes | 9,945,696 bytes |
| Linux x86-64 (GNU) | 13,935,184 bytes | 13,327,920 bytes |
| Linux ARM64 (musl) | 14,465,416 bytes | 13,608,752 bytes |

Each total counts the separate plugin host and the bytes occupied by both command names. The versioned Trail zipapp, source receipt, license, and README are separate files. [Checksummed release archives](https://github.com/vaportown/vapor/releases/tag/v0.7.0)

## Earlier milestones

On December 6, review identified a Rex launch before the durable task write, a dropped Forum dependency projection after sync, and linked questions outside the newest 100 rows. The integration added regressions for each. The standalone Forum documentation reached main at `13e592e`. Trail 0.1.2 introduced attributable Mission receipts, and 0.1.3 added the native model pricing checks used by the final fixture.
