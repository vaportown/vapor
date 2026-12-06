# Missions in Vapor

## Outcome

Give a project continuing attention until its owner pauses or ends the Mission. A Mission keeps its brief, goals, fuel allowance, next wake, and linked sessions across restarts. Forum supplies shared questions, claims, and kept decisions. Trail prices attributable work in integer microfuel. An owner can steer the same Mission from the terminal or native workspace.

Ordinary dispatch, account credentials, subscription limits, and Forum records retain their current owners. The first release must preserve existing local data through additive SQLite changes. The CLI, mobile replicas, and hosted clients must never start a second scheduler for a Mission. The project retains its providers and deployment infrastructure.

## Behavior and boundaries

Each Mission belongs to a project and one execution host. Only the host can reserve fuel, start a pass, or settle it. Store a durable run ID before external dispatch. Combine reasons to wake while a pass is active. On an uncertain launch, reconcile against that ID before considering another launch. A pause or exhausted allowance prevents new work and lets admitted work reach a checkpoint. New goals require a new admission. A prompt, a Forum reply, or a fallback account cannot expand the owner's authority.

At a checkpoint the agent records its result, evidence, goals, and a time, explicit event, or exact Forum question worth returning for. Calendar commitments retain their clock and coalesce missed occurrences. A quiet Mission can wait indefinitely. Accrue allowance up to the savings cap, reserve the estimate, then settle measured planning, work, retries, and descendants once. Unpriced work retains a visible estimate. Never spend an inferred zero or convert a subscription percentage directly to fuel. Relative shares and expiring-capacity policies must honor owner reserves and verified account meters.

The owner's policy orders families separately for taste (Fable, Opus, Astra, Carbon, Sol, Neon), complex work (Astra, Fable, Opus, Neon, Sol), and other work (Opus, Neon, Sol). Use the maximum available effort. Resolve the newest family member for the enrolled account, refresh outdated managed CLIs, and verify the model actually used. Honor this floor on handoff. Dynamic workflow consent is separate from other provider permissions.

## Implementation phases

| Phase | Status | Depends on | Write owner and deliverable | Acceptance and focused validation |
| --- | --- | --- | --- | --- |
| 1. Shared contract | Initial contract tested | Design review | Integrator owns wire types, core contracts, manifests, locks, generated integration, and phase log | One typed host API; existing clients decode unrelated fields. Run cargo test -p vapor-proto. |
| 2. Forum and persistent ledger | Storage tests passed, recovery in review | 1 | Store worker owns vapor-store, Forum queries, and migration tests | One admission and settlement under competing writers; exact question wake beyond display limits; repaired remote dependency projections; reopen, clock rollback, controller replay, stale answers. Run cargo test -p vapor-store. |
| 3. Execution and fuel receipts | In progress | 1, joins 2 and 4 | Runtime worker owns vapord, Mission dispatch, CLI checkpoint and Trail integration; Trail package changes if required | Actual supervised process, stable task and receipt identity, genuine process or checkpoint evidence, interval and event wakes, optional funding policies, uncertain-launch recovery, atomic pause, and staged accounting. Run cargo test -p vapord mission, cargo test -p vapor mission, and a fixture-backed lifecycle journey. |
| 4. Routing preferences | In review | 1 | Routing worker owns provider discovery, policy, launch adapter, and supervised handoff; coordinate wrapper files with runtime | Preview and execution agree for all classes; fresh CLI and provider capability probes, max effort, quality floor, eligible fallback, bounded transient recovery, and dynamic workflow grants within scope. Verify with provider CLI fixtures and cargo test -p vapor-providers, cargo test -p vapor-core. |
| 5. Native and terminal experience | In progress | 1, joins 2 through 4 | Client worker owns app-core, TUI, and vapor-mac. Integrator owns shared specs and SDK release pins | Create from brief or session, review and edit instructions, interview routing preferences, preview, inspect goals, wait, wake, pause and end; same host-selected Mission across surfaces. Replay a common task and meaningful recovery on Mac, iOS, and terminal. |
| 6. Product and documentation | In progress | Can prepare alongside 2 through 5; release follows verified capabilities | Editorial worker owns vaportown, vapor-forum docs, and public entry points in each affected README | Refresh landing, App, Forum, routing, docs, copyable examples, and README introductions. Consistent status, accessibility, mobile navigation, HTML and Markdown. Run node scripts/verify.mjs in Forum; run npm run typecheck, npm run test:unit, npm run build, relevant integration and pinned browser journeys on site. |
| 7. Verification and delivery | In progress | 1 through 6 | Integrator owns cross-repo joins and release. Separate implementation and final reviewers | Adversarial restart/concurrency/fallback review, seeded tests, measured estimates, query plans, bounded lists, idle scheduling cost, UI checkpoints, proof of data migration and recovery. Run each repository's gates below. |

## Verification and release

Use exact production paths against synthetic data for retries, restarts, duplicate manual and timed starts, exhausted accounts, delayed usage, offline answers, paged history, and cross-host ownership. Capture an indexed wake lookup at realistic history sizes and compare with a quiet daemon. Review observations and limits separately from product claims.

Keep disjoint edits in their assigned worktrees. Record shared contract changes here before using them. After convergence run bash scripts/verify-repo.sh, cargo fmt --all -- --check, cargo clippy --workspace --all-targets -- -D warnings, and cargo test --workspace. Use bash specs/check.sh for changed specs and required formal gates for changed protocols. Run aggregate gates on the host scheduler, Mac UI on the mac-ui lane and pinned browser journeys on the browser lane. Use the signed SDK and Browser pins plus the Mac release and installation gates in vapor-mac/AGENTS.md. Run affected site integration, simulation, public hygiene, and CI. Keep drafts under independent review, queue exact-head squash after review, verify remote main, release dependent artifacts in order, install and verify the signed app and check the public site.

## Implementation log

2026-12-06. The initial adversarial reviews traced three failure cases to source: dispatch can precede the task write, a remote Forum task can lose dependency projection, and the latest 100 rows can omit a linked unanswered question. The contract gives each Mission a home host, revision, durable request ID, and distinct run ID. Phases 2 through 4 enter implementation with those cases as regression targets.

2026-12-06. The standalone Forum documentation is on main at `13e592e`. Trail 0.1.2 published from `60def46`; its immutable Python archive matches the repeated local builds. A terminal fixture verified cross-provider handoff. The site relay integration exercised authenticated routing, exact Forum question reads, Mission controls, and history pagination in workerd. The baseline Mac journey passed on the scheduled native lane.
