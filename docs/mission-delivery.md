# Mission delivery plan and evidence

Missions give a project a standing brief, one execution host, and a record of what happened between visits. Owners can start from a project or session and steer the same Mission from the CLI, terminal workspace, or native client. [Owner guide](missions.md)

## Design decisions

- **Authority.** The host stores each request ID and conditional revision. It verifies the project before admission and captures the brief for that pass. Paired clients send commands to the host. Each local wrapper can checkpoint only its own run.
- **Lifetime.** One Mission can pursue many goals. A checkpoint chooses a manual, timed, interval, named-event, or exact Forum-question wake. Competing wake reasons coalesce. End is an owner command.
- **Recovery.** Reservation, launch claim, and process exit are distinct states. The host writes the claim and initial session row together before invoking Rex. Missing Rex leaves a reservation retryable. An uncertain acknowledgement keeps the launch claim until the host has process evidence. Pause refunds an unclaimed reservation. A claimed pass can checkpoint and finish.
- **Fuel.** The host accrues allowance up to the savings cap and reserves the estimate before launch. Trail prices correlated native sessions and workers. Provisional settlement keeps its estimate. A late price takes effect at the original settlement time, preserving subsequent caps, grants, and reservations. Shares divide a daily rate. Spare capacity additionally requires a matching harness, a reference price, and a usable quota forecast. The host rechecks the enrollment revisions and active lease after the forecast returns.
- **Routing.** The host stores editable family preferences for taste, complex, and routine work. It resolves the harness's available model IDs, requests the highest supported effort, and records requested and observed models separately. Model selection and workspace permissions have separate authority.
- **Forum.** Decisions, claims, and answers belong to the project. A question wake names one project question and survives beyond the recent-question display limit. Claim updates and release check the local holder and fence. Disconnected peers can make competing initial claims until their records converge.

## Delivery and verification

The implementation followed four parallel tracks after the host command format and run identity were fixed. Each track joined at the same packaged user journey. [Core integration](https://github.com/vaportown/vapor/pull/76)

| Track | What the release verifies |
| --- | --- |
| Store and Forum | Reopening SQLite, competing commands, exact question wakeups, scoped claims, and out-of-order fuel receipts. |
| Execution and Trail | A daemon restart between reservation and launch, recovery when Rex becomes available, pause during a pass, a Forum answer, and a named event delivered twice. A separate run checks spare subscription capacity. |
| Providers and routing | A qualified model and harness at launch, foreground terminal custody, ranked harness handoff, and deferral when a payer changes or a session releases its lease during a capacity forecast. |
| Clients and relay | Terminal detail and recovery, repeated grant requests, per-host revisions, exact fuel amounts across the relay, and paginated Mission and pass history. The Mac and iPhone builds linked the published Apple SDK. |

The core and Trail releases provide the CLI, daemon, and metering companion. The three release archives each ran the Mission lifecycle and installation tests before publication. [Vapor 0.7.0](https://github.com/vaportown/vapor/releases/tag/v0.7.0) · [Trail 0.1.3](https://github.com/vaportown/vapor-trail/releases/tag/v0.1.3) · [Release checks](https://github.com/vaportown/vapor/actions/runs/47740549891)

Vapor for Mac 0.12.0 lets you start a Mission from Sessions, edit its brief, and grant fuel. Build the iPhone companion from the same tag to steer a paired host. After a lost grant reply, both clients retry with the original request ID so the host credits the grant once. [Signed Mac download](https://github.com/vaportown/vapor-mac/releases/tag/v0.12.0) · [iPhone companion source](https://github.com/vaportown/vapor-mac/tree/v0.12.0/ios)

The public walkthrough lets you try a Mission that runs over its allowance. The guide covers refill timing and linking a pass to a Forum question. [Try the walkthrough](https://vapor.town/app#missions) · [Read the Mission guide](https://vapor.town/docs/missions) · [Forum documentation](https://github.com/vaportown/vapor-forum#readme)

## Reproduce the runtime evidence

Build both binaries and stage the pinned public Trail release beside them. The journey runs a real daemon, CLI, and PTY wrapper in a temporary home. Rex, harnesses, native transcripts, and usage meters are fixtures.

```sh
cargo build -p vapor -p vapord --bins
bash scripts/stage-trail.sh target/debug
python3 scripts/test-mission-lifecycle.py target/debug
```

The repository also registers the journey as `vlint walk mission-lifecycle`. Its two cases verify these outcomes.

1. The restarted host retains the reservation. Harness recovery launches the pass once. Pausing lets the first session finish. The second session receives the owner's exact Forum answer under its requested work class. A retried named event starts a third pass, which spends more than the remaining fuel. A fourth wake stays pending until a grant covers the estimate. Retrying the grant returns the original receipt, and the fourth pass runs once. [Package and routing regressions](https://github.com/vaportown/vapor/pull/82)
2. Recent calibrated measurements admit a spare-capacity pass and produce measured settlement. Stale readings, a distant reset, insufficient interactive reserve, and unpriced usage each defer work.

The verified 0.1.3 zipapp had SHA-256 `07b4a1f07d38e33227c454d8a9db96a381a7484abfc738a7bfb5f9d7ceffbc79`. The release workflow reruns the journey against extracted binaries and their packaged companion. A successful fixture run establishes the package path and its behavior. Each production subscription supplies its own model and quota evidence.

### Reproduce a paired host and client

The relay test connects a released CLI and daemon through the Cloud Relay Worker running locally in `workerd`. It uses temporary homes and test credentials. It replays a grant, checks that paired and local clients see the same fuel shares, and waits for a slow routing preview. With a 0.7.0 host, it checks local shares and verifies that the relay returns `HOST_UPDATE_REQUIRED` for a paired read.

Use the Node version in the website repository’s `.node-version`. From that checkout on x86-64 Ubuntu 24.04, run the commands below. The script checks each downloaded archive against its pinned SHA-256. [Tested website checkout](https://github.com/vaportown/vaportown/tree/1f4fcbbecf3531faec7fdedf8d553c58c8f72a7d)

```sh
npm ci --ignore-scripts
npm run build
VAPOR_TEST_BUILT_WORKER=1 bash scripts/check-released-mission-hosts.sh 0.7.3
```

On x86-64 Ubuntu 26.04, pass `0.7.0 0.7.2` to the same script to compare the first Mission release with the first host that supports paired fuel pools. [Archive verification script](https://github.com/vaportown/vaportown/blob/1f4fcbbecf3531faec7fdedf8d553c58c8f72a7d/scripts/check-released-mission-hosts.sh) · [Paired client and host assertions](https://github.com/vaportown/vaportown/blob/1f4fcbbecf3531faec7fdedf8d553c58c8f72a7d/scripts/test-released-mission-relay.mjs)

The Mac client and an iPhone simulator also read all three shares of a 60-fuel daily pool through the authenticated Worker and a released 0.7.3 host. A CLI preview with nine simulated harnesses returned every route in 16.437 seconds. The production website deployed the same Worker revision. [Website deployment](https://github.com/vaportown/vaportown/actions/runs/47793765151)

With the Mission paused after its first pass, the iPhone simulator answered its Forum question through the relay and kept the decision. The owner resumed the Mission and retried Resume. Both requests returned the same receipt. The next pass received the answer `Favor paper white`. Sending a named event twice launched one further pass. Trail priced all three passes using fixture provider records.

On a 0.7.4 host, both 0.7.3 and 0.7.4 clients showed **waiting for fuel** after an answer arrived with the Mission still in debt. The test covered a daily refill and a zero-refill Mission. Reusing a consumed question at a later checkpoint left the Mission idle. [Vapor 0.7.4](https://github.com/vaportown/vapor/releases/tag/v0.7.4) · [List, detail, and terminal regressions](https://github.com/vaportown/vapor/pull/84)

A separate local test sent five one-off dispatches through the released 0.7.3 CLI and daemon with a fixture provider. Changing the taste order from Fable to Opus selected Opus at maximum effort on the next dispatch. A session with `--provider claude` kept the explicit provider.

## Storage and scheduling checks

The SQLite regression inserts 10,000 Mission records and gives one a deadline. It verifies that the query finds nothing one second before the deadline, finds the due row at the deadline, and uses the `mission_due` index. Another regression places a live session behind nine overdue estimated receipts. The live session appears first in the recovery batch. The supervisor runs at most two probes concurrently and backs off each unresolved receipt on its own schedule. [Store regressions](../crates/vapor-store/src/missions/tests.rs)

On a 10,000-row SQLite WAL database, 10,000 warm lookups using the production query took 1.50 microseconds at p99 with nothing due and 1.75 microseconds with one due row. Both query plans used the deadline index. These measurements cover the database lookup on one Apple silicon host. With 10,000 quiet Missions, the integrated daemon used 10 ms of CPU over a five-second idle sample and served a 64-Mission page in 0.92 ms at p95 across 25 requests. Its resident memory at the end of the sample was 7,248 KiB.

A Release-mode Mac window with 100 rows scrolled 2,032 points over 241 frame intervals on a 120 Hz display. The median interval was 8.333 ms and p95 was 8.358 ms. No interval exceeded 12.5 ms in that run.

Linux CI runs the warm workspace tests after compilation and documentation tests. Each recorded run passed the 10-second limit and exceeded the 4-second target.

| Linux CI run | Warm workspace tests |
| --- | ---: |
| [Vapor 0.6.7](https://github.com/vaportown/vapor/actions/runs/47737943182) | 7.67 s |
| [Vapor 0.7.0](https://github.com/vaportown/vapor/actions/runs/47740517417) | 6.43 s |
| [Vapor 0.7.3 release candidate](https://github.com/vaportown/vapor/actions/runs/47787404973/job/146520924746) | 8.41 s |
| [0.7.3 runtime with the additional fuel and routing regressions](https://github.com/vaportown/vapor/actions/runs/47800281153/job/146564250151) | 8.60 s |
| [Vapor 0.7.4 release candidate](https://github.com/vaportown/vapor/actions/runs/47832232690/job/146673815658) | 8.35 s |

A separate optimized benchmark measures 200 routing decisions across 100 simulated Rex sessions. Dispatch took 2.01 microseconds at p99 on the 0.7.3 candidate and 1.86 microseconds in the following run. The candidate’s terminal parser processed 180.71 MiB/s of colored terminal output.

The Mission model covers admission, competing launch claims, controller restart, cancellation before a worker starts, pause, end, and late measured settlement. TLC generated 8,869 states and exhausted 1,480 distinct states at depth 17 without an invariant violation. The model holds the allowance fixed. SQLite tests exercise refill, savings caps, and explicit grants. [Formal model and reproduction instructions](../specs/README.md)

## Runtime distribution

The archive contains one native runtime under the names `vapor` and `vapord`. Either file can be copied and run under its public name. Cargo builds each command independently for source installations. The package keeps the plugin host in a separate executable and process. The CLI and daemon keep their own entry points, process lifetimes, and panic handling.

Vapor 0.7.3 runs on x86-64 Ubuntu 24.04 with glibc 2.39 and system SQLite 3.45. The release job built and exercised the GNU archive on 24.04, then installed and exercised those same bytes on 26.04. The earlier 0.7.0 through 0.7.2 GNU archives require glibc 2.43. [Vapor 0.7.3 downloads](https://github.com/vaportown/vapor/releases/tag/v0.7.3) · [Ubuntu package checks](https://github.com/vaportown/vapor/actions/runs/47788838005)

The release workflow also builds a static x86-64 archive against musl, with SQLite compiled in, for x86-64 Linux systems whose glibc is older than 2.39, whose C library is musl, or that lack the system SQLite library the GNU archive loads. The static build ships only in releases that carry that archive: 0.7.8 and earlier carry only the GNU archive for x86-64. The static build takes about 1.2 times the glibc build's time on x86-64 in our test workload, the performance-budget tests, which are mostly SQLite work (measured on three runner CPU types), and about the same on ARM64 (one type). In this workload its peak memory was 4.5 to 5.3 MiB above the glibc build's (52.4 to 52.5 MiB against 47.2 to 47.9 MiB); how much memory a long-running daemon keeps has not been measured. Before the static builds gave SQLite its own allocator, the x86-64 static build took about twice the glibc build's time. The installer chooses the static archive on those systems from `getconf GNU_LIBC_VERSION`, then `ldd --version`, and `ldconfig -p` or the library folders for `libsqlite3.so.0`, and decides from the release's `SHA256SUMS`, which it first checks is whole, whether the release carries it. From a release without it, the installer stops with an error and leaves any existing install alone; it installs the GNU archive only when no C library could be identified. A failed download or checksum is an error, never a reason to pick another archive. Before each release, CI installs the static archive with the installer, without a network and on a read-only root, in Ubuntu 22.04, Debian 12, AlmaLinux 9, Alpine, and stock Ubuntu 24.04 (which lacks the SQLite library) containers, and the GNU archive in an Ubuntu 24.04 container with that library added. In each it runs `vapor trail`, starts `vapord`, and has `vapor daemon status` read the daemon's health through its socket. Every musl executable in an archive must have no program interpreter and no shared library. [Container install check](../scripts/test-install-containers.sh) · [Installer release choice](../scripts/test-install-release-choice.py) · [Static check](../scripts/check-static-binary.sh)

CI measures the released files on disk. On Linux x86-64 the full runtime has a 7 MiB limit. All native executables together have a 13 MiB limit, below the 13,863,704 bytes shipped for Linux x86-64 in 0.6.6. CI also builds each role independently with the same toolchain and settings. The macOS, Linux ARM64, and static x86-64 archives have separate caps, including the SQLite library bundled with the musl builds. Each role pays its standalone size less half of the bytes saved by linking them together. The CLI share must fit 3.5 MiB and the daemon share must fit 4 MiB. Separate checks measure startup time and peak resident memory from each public name. [Footprint measurement](../scripts/runtime-sizes.py) · [Startup and health checks](../scripts/test-runtime-footprint.py)

The installer stages the verified release on the destination filesystem, takes a kernel lock on the destination directory, and replaces each public path by rename. Both names point to the same inode on disk. A running process keeps its original inode and lease. A failed rename or handled interruption restores the previously published paths under the lock. After a power loss, rerunning the installer reinstates the complete release.

The published 0.6.7 and 0.7.0 Mac archives were exercised on the same disposable project. The older daemon created a Forum thread, a reply, and a harness lease. The newer daemon read them and created a manual Mission. Starting 0.6.7 and then 0.7.0 again preserved the thread, lease, and Mission. Repeating the original create request returned its recorded result.

| Published native executables | Vapor 0.6.7 | Vapor 0.7.0 |
| --- | ---: | ---: |
| Apple silicon Mac | 10,653,728 bytes | 9,945,696 bytes |
| Linux x86-64 (GNU) | 13,935,184 bytes | 13,327,920 bytes |
| Linux ARM64 (musl) | 14,465,416 bytes | 13,608,752 bytes |

Each total counts the separate plugin host and the bytes occupied by both command names. The versioned Trail companion (a Python zipapp in these releases, a native binary from Trail 0.2.0), source receipt, license, and README are separate files. [Checksummed release archives](https://github.com/vaportown/vapor/releases/tag/v0.7.0)

## Earlier milestones

On December 6, review identified a Rex launch before the durable session write, a dropped Forum dependency projection after sync, and linked questions outside the newest 100 rows. The integration added regressions for each. The standalone Forum documentation reached main at `13e592e`. Trail 0.1.2 introduced attributable Mission receipts, and 0.1.3 added the native model pricing checks used by the final fixture.
