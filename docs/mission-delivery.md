# Mission delivery plan and evidence

Missions give a project a standing brief, one execution host, and a record of what happened between visits. Owners can start from a project or session and steer the same Mission from the CLI, terminal workspace, or native client. [Owner guide](missions.md)

## Design decisions

- **Authority.** The host stores each request ID and conditional revision. It verifies the project before admission and captures the brief for that pass. Paired clients send commands to the host. Each local wrapper can checkpoint only its own run.
- **Lifetime.** One Mission can pursue many goals. A checkpoint chooses a manual, timed, interval, named-event, or exact Forum-question wake. Competing wake reasons coalesce. End is an owner command.
- **Recovery.** Reservation, launch claim, and process exit are distinct states. The host writes the claim and initial session row together before invoking Rex. Missing Rex leaves a reservation retryable. An uncertain acknowledgement keeps the launch claim until the host has process evidence. Pause refunds an unclaimed reservation. A claimed pass can checkpoint and finish.
- **Fuel.** The host accrues allowance up to the savings cap and reserves the estimate before launch. Trail prices correlated native sessions and workers. The host checks the charge against the reservation and available fuel. If the charge exceeds their sum, the host records the crossing and the wrapper stops its client. After exit, the host holds the larger of the estimate and the recorded crossing until Trail supplies a final price. A late price takes effect at the original settlement time, preserving subsequent caps, grants, and reservations. Shares divide a daily rate. Spare capacity additionally requires a matching harness, a reference price, and a usable quota forecast. The host rechecks the enrollment revisions and active lease after the forecast returns.
- **Routing.** The host stores editable family preferences for taste, complex, and routine work. It resolves the harness's available model IDs and records requested and observed models separately. For Astra, the host [requests `persistent` when Codex offers it](missions.md#choose-the-model). Model selection and workspace permissions have separate authority.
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

Build both binaries and stage the pinned public Trail release beside them. The journey runs the daemon, CLI, and PTY wrapper in a temporary home. Rex, harnesses, native transcripts, and usage meters are fixtures.

```sh
cargo build -p vapor -p vapord --bins
bash scripts/stage-trail.sh target/debug
python3 scripts/test-mission-lifecycle.py target/debug
```

The repository also registers the journey as `vlint walk mission-lifecycle`. The replay verifies these outcomes.

1. The restarted host retains the reservation. Harness recovery launches the pass once. Pausing lets the first session finish. The second session receives the owner's exact Forum answer under its requested work class. A retried named event starts a third pass, which spends more than the remaining fuel. A fourth wake stays pending until a grant covers the estimate. Retrying the grant returns the original receipt, and the fourth pass runs once. [Package and routing regressions](https://github.com/vaportown/vapor/pull/82)
2. Recent calibrated measurements admit a spare-capacity pass and produce measured settlement. Stale readings, a distant reset, insufficient interactive reserve, and unpriced usage each defer work.
3. A session read that overlaps a summary update returns the chapter and the pending turn or its published summary. Editing the source of an earlier turn hides the chapter and reply excerpt.
4. A tool call stays open while the recorded charge rises from 300 to 500 fuel at the same file size and timestamp. The wrapper stops the client and the host holds 500 fuel. After the tool result arrives, Trail prices the completed turn at 500.15 fuel. Run this case with `python3 scripts/test-mission-lifecycle.py --case fuel target/debug`.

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

On a 0.7.4 host, both 0.7.3 and 0.7.4 clients showed **waiting for fuel** when an answer arrived before the Mission had repaid its fuel debt. The test covered a daily refill and a zero-refill Mission. Reusing a consumed question at a later checkpoint left the Mission idle. [Vapor 0.7.4](https://github.com/vaportown/vapor/releases/tag/v0.7.4) · [List, detail, and terminal regressions](https://github.com/vaportown/vapor/pull/84)

A separate local test sent five one-off dispatches through the released 0.7.3 CLI and daemon with a fixture provider. Changing the taste order from Fable to Opus selected Opus at maximum effort on the next dispatch. A session with `--provider claude` kept the explicit provider.

## Storage and scheduling checks

The SQLite regression inserts 10,000 Mission records and gives one a deadline. It verifies that the query finds nothing one second before the deadline, finds the due row at the deadline, and uses the `mission_due` index. Another regression places a live session behind nine overdue estimated receipts. The live session appears first in the recovery batch. The supervisor runs at most two probes concurrently and backs off each unresolved receipt on its own schedule. [Store regressions](../crates/vapor-store/src/missions/tests.rs)

On a 10,000-row SQLite WAL database, 10,000 warm lookups using the production query took 1.50 microseconds at p99 with nothing due and 1.75 microseconds with one due row. Both query plans used the deadline index. These measurements cover the database lookup on one Apple silicon host.

With 10,000 quiet Missions, the integrated daemon used 10 ms of CPU over a five-second idle sample and served a 64-Mission page in 0.92 ms at p95 across 25 requests. Its resident memory at the end of the sample was 7,248 KiB.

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

### Which Linux archive the installer chooses

On an x86-64 host, the distribution name alone cannot tell you which binary to install. Two machines on Ubuntu 24.04 can need different archives because one lacks the SQLite runtime library.

| Linux host | Archive the installer selects |
| --- | --- |
| x86-64 with glibc 2.39 or later and `libsqlite3.so.0` | GNU, linked to the system libraries |
| x86-64 with older glibc, musl, or no system SQLite library | Static musl, with SQLite included |
| ARM64 | Static musl, with SQLite included |

<!-- watch[install.glibc] -->
The [installer](../scripts/install.sh) checks `getconf GNU_LIBC_VERSION` and falls back to `ldd --version`. It looks for SQLite in `ldconfig -p` and the system library directories. Set `VAPOR_TARGET` to select a build for your architecture explicitly. Forcing the GNU build on a host that lacks either library can leave you with a binary that cannot start.

The installer checks the release's `SHA256SUMS` before choosing an archive. If it cannot identify the C library, it prefers static musl and can use GNU when the release lists only GNU. If it knows the host needs musl and the release lacks that archive, it stops before replacing the installation. A download or checksum failure stops the install. [Release choice tests](../scripts/test-install-release-choice.py)

For a pinned release, check the tag. Through 0.7.8, x86-64 Linux releases offered only GNU. Releases 0.7.0 through 0.7.2 require glibc 2.43. The [0.7.3 release](https://github.com/vaportown/vapor/releases/tag/v0.7.3) ran with glibc 2.39 and SQLite 3.45 on Ubuntu 24.04. The [release job](https://github.com/vaportown/vapor/actions/runs/47788838005) installed and ran the same archive on Ubuntu 26.04.

### What the Linux checks measure

The [container test](../scripts/test-install-containers.sh) installs without a network on a read-only root. On Ubuntu 22.04, Debian 12, AlmaLinux 9, Alpine, and stock Ubuntu 24.04 without SQLite, it expects musl. Adding SQLite to Ubuntu 24.04 changes the expected archive to GNU. In each container, the test runs `vapor trail`, starts `vapord`, and calls `vapor daemon status` through the local socket. A [separate check](../scripts/check-static-binary.sh) rejects a musl executable with a program interpreter or a shared library dependency.

The performance tests spend most of their time in SQLite. Treat the figures below as measurements of that workload. They do not estimate how much memory a long-running daemon retains.

| Measurement | Static build compared with glibc |
| --- | --- |
| Elapsed time on x86-64, three runner CPU types | About 1.2 times as long. Before SQLite had its own allocator, it took about twice as long. |
| Elapsed time on ARM64, one runner CPU type | About the same |
| Peak memory | 52.4 to 52.5 MiB for static versus 47.2 to 47.9 MiB for glibc, a difference of 4.5 to 5.3 MiB |

### Release size limits

<!-- claim[release.archive] -->
CI measures the files after extraction. The two command names share the runtime image, so the [archive check](../scripts/runtime-sizes.py) counts the image once, adds the plugin host, and checks the bundled Trail executable separately. To see the limits in MiB for this checkout, run the command below from the repository root.

```sh
jq -r '.releaseTargets | to_entries[] | [.key, .value.imageMiB, .value.executablesMiB] | @tsv' budgets.json
```

<!-- watch[release.archive] -->
The second column limits the runtime alone. The third limits the runtime plus the plugin host. The musl images include SQLite. Read `trailExecutableMiB` in [the same file](../budgets.json) for Trail's separate 6.25 MiB limit.

| Release target | Runtime (MiB) | Runtime and plugin host (MiB) |
| --- | ---: | ---: |
| Linux x86-64 (GNU) | 22.75 | 28.75 |
| Linux x86-64 (musl) | 24 | 31.25 |
| Linux ARM64 (musl) | 19.25 | 25.75 |
| Apple silicon Mac | 17.25 | 22.75 |

<!-- claim[release.shares] -->
[Linux CI](../scripts/check-budgets.sh) also builds the CLI and daemon separately to measure each one's share of the runtime. It subtracts half the bytes saved by linking them together from each standalone size, rounding each share up to a whole byte. The limit is 10 MiB for the CLI share and 12.75 MiB for the daemon share. See `vapor_bin_mb` and `vapord_bin_mb` in [the budgets](../budgets.json).

[Startup and health tests](../scripts/test-runtime-footprint.py) measure startup time and peak resident memory for each command.

### Upgrading an installation

<!-- claim[install.layout] -->
For a non-root installation under your home directory, the installer links the commands through `current`. An upgrade switches `current` to a new release directory in one rename. As root or outside your home directory, the installer replaces each executable by rename.

The published 0.6.7 and 0.7.0 Mac archives were exercised on the same disposable project. The older daemon created a Forum thread, a reply, and a harness lease. The newer daemon read them and created a manual Mission. Starting 0.6.7 and then 0.7.0 again preserved the thread, lease, and Mission. Repeating the original create request returned its recorded result.

| Published native executables | Vapor 0.6.7 | Vapor 0.7.0 |
| --- | ---: | ---: |
| Apple silicon Mac | 10,653,728 bytes | 9,945,696 bytes |
| Linux x86-64 (GNU) | 13,935,184 bytes | 13,327,920 bytes |
| Linux ARM64 (musl) | 14,465,416 bytes | 13,608,752 bytes |

Each total counts the separate plugin host and the bytes occupied by both command names. The versioned Trail companion (a Python zipapp in these releases, a native binary from Trail 0.2.0), source receipt, license, and README are separate files. [Checksummed release archives](https://github.com/vaportown/vapor/releases/tag/v0.7.0)

## Earlier milestones

On December 6, review identified a Rex launch before the durable session write, a dropped Forum dependency projection after sync, and linked questions outside the newest 100 rows. The integration added regressions for each. The standalone Forum documentation reached main at `13e592e`. Trail 0.1.2 introduced attributable Mission receipts, and 0.1.3 added the native model pricing checks used by the final fixture.
