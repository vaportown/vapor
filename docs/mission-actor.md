# Find out whether a Mission command ran

A guide editor asks a Mission to save the name of a preset. The host accepts the command, then the connection drops. After a restart, the editor sends it again and gets `queued`. Has the host queued the same change twice?

Run the [receipt example](../examples/mission-receipt.py) from the repository root on macOS or Linux. It uses Python 3, a temporary home, and two successive runs of `vapord`. It starts no agent and discards the store when it exits.

```sh
cargo build --locked -p vapor -p vapord
python3 examples/mission-receipt.py "${CARGO_TARGET_DIR:-target}/debug"
```

```text
Admission queued
Receipt done fx=1:2.0 ok
Replay queued
Changed arguments rejected with HTTP 409
Original receipt unchanged
```

**The reply records admission. The receipt records progress.** Repeating a request returns the original reply, even after the change has taken effect. Look up the request to decide what to do next.

The example creates a Mission with the request ID `guide-check`. It then submits this command under that Mission.

```json
{
  "request_id": "choose-preset",
  "command": "state.set@1",
  "args": {"path": "/preset", "value": "Lantern"}
}
```

Only the Mission’s own state changes. The example reads the receipt, restarts the daemon on the same store, and submits the same request again. When it substitutes `Felt` for `Lantern` under that ID, the host refuses the change. The original receipt survives both retries.

For a Mission that watches for releases and starts an agent, see [Give a project a Mission](missions.md). This page covers the local actor API, its storage protocol, and the parts of the design you can exercise in [kernel tests](#verification).

## Inspect the host

The [migration plan](../crates/vapor/src/mission.rs) reads the local store without starting a daemon or creating a host identity. You can run it with the actor turned off.

```sh
vapor mission migrate --plan --implicit
```

An empty home returns the following plan.

```json
{"sessions":0,"with_stay":0,"v1_passes":0,"to_create":0,"anomalies":[]}
```

A **stay** records when a session belonged to a Mission. Compare the session count with sessions that have a stay, passes from version 1, and sessions that need an implicit Mission. Look in `anomalies` for dangling references before changing the configuration.

[`vapord` reads the level](../crates/vapor-store/src/mission_shadow.rs) at startup. `VAPOR_KERNEL` takes precedence over the `kernel` key in `~/.config/vapor/kernel.json`. For example, `{"kernel":"shadow"}` enables bookkeeping on the next start if the variable is unset.

| Level | What runs on the host |
| --- | --- |
| `off` (default) | The host skips actor bookkeeping. Version 1 Missions use their usual path at all three levels. |
| `shadow` | The daemon records child membership. Use `vapor doctor` to find gaps. The local tables stay outside session metadata, the event log, and the sync outbox. |
| `on` | The daemon also accepts authenticated actor commands and executes journaled effects. The example selects this level for its temporary host. |

Startup repair visits at most 500 rows per batch. On a new launch, the session and first stay commit together. A native resume keeps the logical child name and raises its generation. The old stay keeps its original generation, so a late exit from the old process cannot settle the new start.

## Keep a running session

<!-- claim[mission.keep] -->
Use the CLI on the session’s host, outside a wrapped session. Check that `vapor mission --help` lists `keep`, `kept`, and `prompt`, and that `GET /v2/meta` lists `local-session-keep-v1`. The host offers these controls only at level `on`. If either check fails, leave the session running. These local controls use actor IDs. They are separate from version 1 Mission briefs and the portable command vocabulary.

<!-- claim[mission.keep] -->
Select a running session in the host’s session list. Copy its host ID, record ID, creation time and wrapper session ID together. Use the four field names in `vapor mission --help` for the [subject](../crates/vapor-proto/src/session_approval.rs). Save a JSON object with that `subject` and a fresh `request_id` in `keep-sample.json`. This example uses `keep-sample` as its ID.

<!-- watch[mission.keep,mission.admission] -->
```sh
vapor mission keep --json-stdin < keep-sample.json
vapor mission request root keep-sample
vapor mission kept
```

<!-- claim[mission.keep] -->
Keep returns the session’s own Mission ID. The host adds one journal entry while the wrapper continues with the same Trail. It starts no work. An expired or replaced wrapper gives `409 session`. Select the live session again before trying to keep it.

<!-- claim[mission.keep] -->
Find that ID in `kept`. Each page contains up to 32 Missions. When `next` contains an ID, pass it to `vapor mission kept --after ID`. A row shows the project, if any, along with the status, revision and whether you can send a prompt. The session link appears only when the host can identify a single live child.

<!-- claim[mission.keep] -->
The host uses the Mission’s project even when your prompt starts with another `@project`. When the Mission has no project, the host can use the prefix or words in your prompt to choose one.

<!-- claim[mission.keep] -->
To start more work, use the exact Mission ID and displayed revision from a row with `can_prompt` set to `true`. Replace the sample host and revision below with that selection. The prompt can contain up to 8,192 UTF-8 bytes. The command arguments must also fit in 16 KiB after JSON escaping.

<!-- watch[mission.keep,mission.admission] -->
```sh
vapor mission prompt "$mission" --json-stdin <<'JSON'
{"request_id":"compare","host_id":"sample-host","expected_revision":2,"prompt":"Compare the second sample."}
JSON
vapor mission request "$mission" compare
```

<!-- claim[mission.keep] -->
A `queued` reply means the host accepted a new child launch. The first wrapper receives no input. A receipt showing `waiting_slot` means the launch is waiting for capacity. Check the same receipt again. On `409 stale`, reload the list and confirm the selection before submitting a new request. If a reply goes missing, repeat the identical input with the same ID, even after a restart.

## Test a lower hourly limit

<!-- claim[mission.limits] -->
Use a disposable local host for this experiment. Older hosts can ignore an approved limit. Follow the [headless replay](../AGENTS.md#terminal-session-replays-and-ui-token-generation) to test it with scripted sessions. The host needs the `mission-limit-preview` build feature, `VAPOR_KERNEL=on`, and `VAPOR_MISSION_LIMIT_PREVIEW=1`. Check for `local-mission-limit-preview-v1` in the local `/v2/meta` response before proceeding.

<!-- claim[mission.limits] -->
As the person on that host, choose a kept Mission and a limit below its current hourly allowance. Use the host ID and Mission revision from the list in place of the sample values.

<!-- watch[mission.limits] -->
```sh
vapor mission limits "$mission" --json-stdin <<'JSON'
{"action":"preview","host_id":"sample-host","expected_revision":2,"starts_per_hour":1}
JSON
```

<!-- claim[mission.limits] -->
Check the Mission, project, and `effective_before` in the review. The patch keeps one session slot and lowers the hourly limit without a model call. A stricter project limit takes precedence. Accepting also prevents moving children into or out of this Mission under the default grant.

<!-- claim[mission.limits] -->
Use `discard` to cancel the proposal. To apply the limit, replace the sample ID below with the exact `proposal_id` you reviewed. You cannot raise an approved limit here.

<!-- watch[mission.limits] -->
```sh
vapor mission limits "$mission" --json-stdin <<'JSON'
{"action":"accept","host_id":"sample-host","proposal_id":"sample-id"}
JSON
```

<!-- claim[mission.limits] -->
If the reply goes missing, use `status` with the same IDs or repeat the acceptance. A different preview replaces the pending proposal. If the Mission or settings change, request a fresh preview. Turning off editing on this build hides the control and preserves the approved limit.

## Read a request on its host

Use the same identity and machine that submitted the request. For the example above, these are the equivalent lookups on that host, with `mission` set to the ID returned by `start`. The script performs both inside its temporary environment.

```sh
vapor mission request root guide-check
vapor mission request "$mission" choose-preset
```

Creation belongs to `root`. Each subsequent command belongs to the Mission it targets. In this example, creation completed without a session launch, so its receipt has `effect: null`. The preset command returned this receipt.

```json
{
  "entry": "done",
  "step": 2,
  "effect": {"key":"fx=1:2.0","state":"ok","reason":null,"result":{}}
}
```

First read `entry`. A pending entry may have no step or effect. A completed step can have an outside effect waiting for a result. Read `effect.state` before relying on `effect.result`. [The invoice example](browser-missions.md#recovery) follows a browser read across a lost reply.

| Local CLI | Authenticated route |
| --- | --- |
| `vapor mission keep --json-stdin` | `POST /v2/missions/keep` keeps the selected session’s Mission. |
| `vapor mission kept` | `GET /v2/missions/kept` lists kept Missions on the host. |
| `vapor mission prompt ID --json-stdin` | `POST /v2/missions/{id}/prompt` requests a new child at the selected revision. |
| `vapor mission limits ID --json-stdin` | `POST /v2/missions/{id}/limits` reviews a lower hourly limit on an opted-in test host. |
| `vapor mission start --json-stdin` | `POST /v2/missions` creates an actor and optionally requests a session start. |
| `vapor mission command ID --json-stdin` | `POST /v2/missions/{id}/commands` admits a command. |
| `vapor mission request ID REQUEST_ID` | `GET /v2/missions/{id}/requests/{request_id}` retrieves a receipt for this issuer. |

The [routes](../crates/vapord/src/mission_commands.rs) limit the request body to 64 KiB, or 4 KiB for Keep. [Admission](../crates/vapor-store/src/mission_effects/admission.rs) limits serialized command arguments to 16 KiB and checks the command and its issuer. The Mission, issuer, and request ID identify one submission. An ID used by someone else gives you no access to their receipt.

| Response | What to check |
| --- | --- |
| `403 grant` | A person can submit the preset change. A session can read its own receipts, but the host refuses new session-issued commands. Even a person cannot issue every command in the kernel catalogue. |
| `404 mission` or `404 request` | Check the host, level, Mission ID, and submitting identity. Use `root` for creation. |
| `409 request_reused` | The arguments changed. Read the first receipt. Use another ID only if you intend another action. |
| `409 claim_lost` or `409 ended` | The host lost the claim or the Mission ended. Check ownership and status before planning any work. |
| `422 invalid` | Check the operation, version, argument object, and size. |
| `429 rate` | The ordinary mailbox lane is full. Retry the same request after it drains. |

A session launch accepts an inline prompt, project, absolute working directory, harness, and logical child name. The executor refuses unsupported constraints. Dispatch uses a stable key. A wrapper receives a prompt through its durable inbox. When delivery is uncertain, the executor records a problem notification and watches the receipt without sending the prompt again.

## The pieces

The rest of this page describes the [kernel](../crates/vapor-kernel/src/lib.rs). Its tests cover more cases than the host API exposes, including supervision, decisions by rules or a manager, and grants. The [JavaScript engine](programs.md) runs separately in library tests.

| Record | What it preserves |
| --- | --- |
| Mission | Parent, lifetime (kept or ephemeral), state for rules, status (`active`, `paused`, `ending`, or `ended`), and revision. |
| Mailbox | Ordered entries for child events, commands, questions, answers, results, and timers. Pause, resume, and end take priority in the control lane. A paused Mission reads only that lane. |
| Issuer | The admission path identifies a person, session, client, root rule, or the kernel. Entry text and handlers cannot change that identity. |
| Journal | One row per step and per effect. Recovery uses it to finish or classify work. A handler reads its input and state to decide what to do. |
| Child | A named session or child Mission with one parent. A native resume keeps the name and restart history. Each start raises the generation, even if a name returns after a move. |

## The step

The example’s second step consumes the preset request. A handler prepares the new state and effects outside the store lock. The commit succeeds only if the Mission’s revision matches what the handler read.

A move, an answer, a timer, a handover, or the start or result of an effect can invalidate that read. The commit then writes nothing and the handler prepares again. A successful transaction consumes the entry and writes the state, revision, step, changed children, and all effect rows together. A step that records an answer can raise the revision more than once. A crash before commit leaves the entry available with its original state.

Read `fx=1:2.0` as host claim 1, step 2, effect 0. Its full address is `mission/<id>#fx=1:2.0`. An executor can use that address to identify a retry. It also determines the ID of a child Mission created by that effect. Different host claims yield different addresses. A separate `once` key can limit an action to one start per pull request, for example. It lasts for the Mission’s lifetime and takes effect when the action starts. A refusal leaves the key free.

The kernel records which stage proposed each effect and checks the Mission’s grants. All the constraints matter, including command family, scope, harness, folder, and expiry. A Mission can hold up to 32 grants and sit up to four levels below the root.

An invalid effect fails with its reason and the rest of the step can commit. Examples include starting while inactive, reusing a live child’s name, referring to missing input, or starting a child or prompt whose earlier outcome is unknown.

## The journal protocol

The preset change stays in the store. Its result commits with the step, as do local timers and questions. An effect outside the store, such as launching a session or sending a prompt, crosses three transaction boundaries.

1. **Plan the work.** The step writes an effect row. Recovery can find an action that never started.
2. **Record the start.** Before touching the outside system, a transaction checks membership, status, conflicting unknown results, and the `once` key again. It writes `started` for an admitted effect.
3. **Record the result.** The executor’s answer and any resulting mailbox entry commit together. A session’s own start or exit report can settle its start first. The later executor reply then finds the outcome recorded.

## The three results

| Result | Evidence | What happens next |
| --- | --- | --- |
| `ok` | The executor can confirm the outcome. | A result entry arrives if the step requested one. |
| `failed` | The action cannot happen, or the command reports a defined failure. | An entry lets the Mission choose a response. The executor does not repeat the action. |
| `unknown` | The executor lacks enough evidence. | The Mission blocks the same command on the same subject while the outcome is unresolved. |

Suppose the daemon stops after it queues a prompt. If recovery can cancel the unclaimed row in the same transaction, the wrapper cannot take it later. The result can be `failed`. If the wrapper claimed the row first, delivery may have happened. Recovery records `unknown`. Renaming the request cannot make a second delivery safe.

The kernel models three ways to resolve uncertainty. A confirmed action settles as having happened. For an action unsafe to repeat, only a person can say it did not happen or ask to retry. A rule may confirm that it happened or leave it unknown. Stopping a session is safe to repeat.

An effect with a `once` key offers no retry under that key. After a person rules out delivery, the Mission can plan again with another key. A late outcome question for an ended Mission goes to the person for the record and can never start new work.

## Questions to you

In the kernel model, a Decision visits the Mission’s rules, program, manager, and finally the person. Each stage needs the relevant grant when it records an answer. A stage with no answer passes the question on immediately. Paused and ending Missions pass questions to the person, as do choices reserved for a person.

If the session moves, the old Mission withdraws its question. The new Mission gives it a fresh ID and starts at the first stage. An answer addressed to the old ID cannot settle it.

## The vocabulary

Look up a command in [vocabulary 1](../crates/vapor-kernel/tests/fixtures/vocabulary-1.json). The catalogue records the version, command class, grant family, subject, arguments, failure reasons, allowed issuers, and implementation status. It also lists shared outcomes, choices for each Decision, and permission modes. Tests regenerate the catalogue from [its Rust definitions](../crates/vapor-kernel/src/vocabulary.rs) and compare it with the fixture. The [event registry](../crates/vapor-events/tests/fixtures/registry-1.json) has a separate comparison.

The **kernel** and the **host API** answer different questions. For example, the kernel catalogue reserves `mission.create`, `mission.command`, and `request.read`. The host implements the [HTTP requests above](#read-a-request-on-its-host) using its own admission and storage code. To see what the command route accepts, check [the host’s list](../crates/vapor-store/src/mission_effects/admission.rs) and the issuer column together. A person may issue `state.set@1` but gets `403` for `mission.finish@1`.

| Kernel refusal | What it means |
| --- | --- |
| `invalid` or `version` | The kernel cannot read the intent or recognize the name, or the version is malformed or unsupported. Use a name such as `state.set@1`. |
| `grant` | The issuer cannot issue that command. A handler proposing an effect outside its stage’s authority fails the same check. |
| `person_only` | A control entry such as pause, resume, end, reopen, a definition change, or a grant change requires a person or the kernel. |
| `not_built` | The vocabulary names an operation the kernel refuses, such as withdrawing a question, reporting a check, keeping or splitting a Mission, or acting under client grants. |

Admission writes nothing when it refuses an entry. The router and kernel can supply child, timer, result, and question entries. The router cannot supply a command or control. A root rule can command only the root and reaches other Missions by message. Only the kernel or a root rule can issue messages. The kernel’s internal issuer for retries and endings has no public constructor.

A permission list narrows from left to right. For example, `full_auto`, `reviewed`, `ask` narrows at each step. The default is `ask`. The widest mode, `harness`, may appear only on its own. These are validation rules. An accepted list grants no rights by itself.

## Clocks

If a laptop sleeps for an hour, should the Mission spend that hour waiting for a process to stop? The caller gives the kernel two clocks.

| Clock | Advances during sleep? | Uses |
| --- | --- | --- |
| Awake time | No | Restart windows, both shutdown timers, and handover of a lost child |
| Calendar time | Yes | Question deadlines, Mission timers, and grant expiry |

## Children and the end of a Mission

A parent records the session ID as soon as it plans a child’s start. Ending the Mission can then find that child even before launch completes. A name can have only one start in flight. A child’s name can differ from its template so separate attempts can use the same template.

**Failure and loss require different responses.** A failed child can restart only in an active, kept Mission, with restart enabled and capacity in its restart window. The default is three restarts in an hour of awake time starting with the first restart. An ephemeral Mission never restarts a child.

A lost process might be running. The kernel waits for evidence of exit before it permits a restart. An active Mission asks the process to stop. After two awake minutes without resolution, the root supervisor takes responsibility. A question about a lost child never offers a restart.

### Move a child with an exit in flight

Suppose the router has delivered an exit to Mission A, but A has not processed it when the child moves to Mission B. **B handles the exit.** The move invalidates any step A prepared for that entry. B can restart the failed child if its policy permits.

1. The move names the parent it expects. The source can be ending. The target must be active or paused. A mismatch leaves both Missions unchanged.
2. One transaction moves pending and held entries with their keys, generations, and log sequences. B processes them in log order ahead of later arrivals for that child. A lost child’s handover timer moves too, whether armed or fired and waiting. A key collision in B refuses the move with `NameTaken`.
3. The new stay starts at the first logged event the router has yet to deliver, or at the move event if none is waiting. Unrouted events go to B. When the router reaches the move event, it emits `child.left` for A and `child.joined` for B. A receives no later work for that child.

### End a Mission

Ending fails planned starts and asks children to stop. After two awake minutes, the root supervisor takes children that have yet to exit, together with their waiting entries. Their names become `<mission id>/<child name>`.

The end transaction closes entries for children that exited with reason `ended`. Root never steps those entries. The parent can end only when no child entry waits and no child runs under it. It withdraws open questions, so a late answer cannot restart work.

An ephemeral Mission ends when its last child exits and the child entries drain, even if a rule asks for more work. If the first start failed or was refused, it ends with `failed` and the reason.

## Verification

Run the protocol tests, the store tests, and the simulator separately to see what each one covers.

```sh
cargo test -p vapor-kernel --lib
cargo test -p vapor-store mission_shadow::
cargo test -p vapor-store mission_effects::
cargo test -p vapord mission_routes_keep_the_recorded_issuer_on_commands_replays_and_reads
cargo test -p vapor-sim --test dst_suite kernel_sim::
```

- [Kernel scenarios](../crates/vapor-kernel/src/tests/) turn each of the 63 rules off individually and require a scenario to fail. A compile-fail test on [`Admission`](../crates/vapor-kernel/src/mailbox.rs) guards its production constructor. The simulator enables a fixture through a build feature.
- [Interleavings](../crates/vapor-kernel/src/tests/interleave.rs) try every pair of 21 operations from three starting states. They prepare a step, run the other operation, and attempt the commit. An unconditional commit fails this test. Random sequences over two kept or ephemeral Missions check the same invariants.
- Property tests check grant containment as a partial order, that `meet` stays within both grants, and that a permission list narrows under its ceiling. They check person-only decisions and admission for each command and issuer.
- [Shadow tests](../crates/vapor-store/src/mission_shadow_tests.rs) use temporary SQLite stores for startup repair, migration, and replays. [Effect tests](../crates/vapor-store/src/mission_effects/tests.rs) cover reservation rollback, prompt recovery, and late receipts. The [route test](../crates/vapord/src/mission_commands.rs) checks identity at submission, replay, and lookup.

### Crash and recovery tests

The [simulator](../crates/vapor-sim/src/kernel/) uses in-memory tables, request rows, issuer paths, fuel, and a lock per Mission. A simulated crash discards the daemon’s memory. Recovery sees only stored rows. The scheduler can interrupt each kind of transaction before and after the write. It separates the two clocks, disconnects wrappers, and simulates an executor that fails, hangs, answers twice, answers for another key, or reports uncertainty.

| Area | What the tests look for |
| --- | --- |
| Progress | Revisions and generations never fall. A stale commit changes nothing. After three losses a step with the Mission lock commits. Control precedes ordinary work. |
| Execution | Each effect runs at most once in the simulation, after its row exists. A failed request cannot be taken later. An unknown start leaves its child starting until observed. Simulated fuel stays nonnegative. |
| Children | One live parent per session, one process per running child, one start in flight per name, and a session for each child row. An ephemeral Mission never restarts a child. An ending Mission never plans a start. |
| Moves | Only the named source releases the child. The target receives the waiting entries in order and owns the timers. A Mission cannot consume entries for another parent’s child. The router emits move notifications at the log boundary. |
| Authority | The stored path restores each issuer. Root rules cannot command other Missions. Only the person’s path supplies a person’s answer. Each routed `needs_you` report gets its own entry. |
| Decisions | One record per question or reopening. A stage cannot hold a question it lacks authority to answer. Unanswered questions pass to the person. An outcome question opened after a Mission ends belongs to the person and offers no retry. |
| Shutdown | Supervision timers count awake time. No child entry disappears. Only handed-over children leave entries with root. An ended Mission holds no live child or waiting entry. At rest, effects settle, empty ephemeral Missions end, and reported exits disappear from the running set. |

[The simulation suite](../crates/vapor-sim/tests/kernel_sim/mod.rs) targets moves with work in flight, including a lost child with its handover timer armed. Five seeds cover the timed crash points and decisions answered by a rule, a person, or a deadline. A repeated seed must produce the same trace byte for byte.

Use the release build for the wider run.

```sh
cargo test -p vapor-sim --release --test dst_suite kernel_sim::kernel_wide_run -- --exact --nocapture
```

It runs 2,000 seeds and crashes at every transaction boundary of three complete runs. Disabling one of 26 selected rules must break its named invariant at a pinned seed. Fourteen run in the timed suite and twelve more in release. For each remaining rule, the release run searches up to 300 seeds and reports what it catches. [The Python validator](../specs/validate_trace.py) checks the visible actions against a separate description of the models. It does not run TLC on the traces.

### Limits of the evidence

The simulator uses a fixed handler in place of the rule interpreter, programs, and managers. It models imports through revision changes alone. The host loop, SQLite persistence, and calls to outside systems need separate tests. The restart window and limit (`RestartBound`) and the kernel table checks share logic with the implementation. They can miss the same mistake.

For `UnknownPendingRefused`, the [simulation](../crates/vapor-sim/src/kernel/checks/unknown.rs) compares the two original requests independently of the kernel’s derived subjects. The [store tests](../crates/vapor-store/src/mission_effects/tests/recovery.rs) count attempts and applications at a synthetic receiver across a database reopen. Losing the acknowledgment must leave one application. A late receipt resolves the same request. Allowing a claimed prompt to return to the queue in a disposable database demonstrates the duplicate that the test must catch.

Keep the scenarios for prompts, logical child identity, generation floors, late reports, restarts with uncertain outcomes, missing decision grants, moves that invalidate planned effects, and grant changes at application time. A simulated executor’s second check can hide a missed refusal. The standard simulated Missions also give handlers the grants they ask for.

The [Mission lease model](../specs/README.md#6-one-running-host-for-a-kept-mission-missionclaimleasetla-missionclaimchaintla) checks that a kept Mission runs unattended on one computer at a time under its clock and lease assumptions. A person can choose `start now` to override the wait.
<!-- spec[verify claim.one-holder] -->
