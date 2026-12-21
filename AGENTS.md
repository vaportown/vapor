# Vapor: agent and engineering guidelines

Vapor is a source-available (FSL-1.1-MIT) subscription router, shared client state and plugin runtime (`vapor-app-core`, `vapor-store`, and `vapor-plugin-host`), and in-place terminal session wrapper for **Claude Code**, **Codex**, and **Antigravity (`agy`)** on **macOS** and **Linux**, with optional **Rex** pane dispatch.

<!-- hraness-vapor:start -->
## Working on Vapor

Before changing Vapor, read the original project requests, full conversations, notes, and reviews you have permission to use. Keep private material local. Treat history as evidence. Give the most recent direction the most weight. State what the person wants to accomplish in their words and name any gaps in the evidence.

Question the model behind the problem. Compare different approaches with the same example, including what you can remove or reuse. Check primary sources where the choice depends on them. Coordinate with active work. Keep each fact in one place.

Prove the smallest useful change from start to finish before extending it. Try an interruption and a bad input. For a screen, use it from a fresh start at narrow and wide sizes. Check what people can see and do while data changes. Measure before and after. Lead with the result, show the evidence, and say what remains untested.
<!-- hraness-vapor:end -->

## Agent access

Give each Vapor feature a command or API an agent can use from a session without a terminal. Cover onboarding and sign-in. Let the agent inspect progress, initiate the next step, and tell whether it finished. Keep passwords, payment details, and decisions that require a person in a separate prompt they control. Test the agent path from a fresh profile, after cancellation, and on return.

## Core engineering principles

1. **Velocity and rigor, zero verification theater:**
   Use each verification tool strictly where it has the highest bug-catching return. Never burden fast-iterating UI or glue code with heavy formal proofs, and never skip formal invariants on load-bearing concurrency or untrusted-input parsers.
2. **Sub-5-second inner loop:**
   - Local `cargo test --workspace` must stay **under 5 seconds** (no sleeps, no external network calls, and no flaky wall-clock timing).
   - Real-PTY session tests wait on pacing timers rather than the CPU, so `crates/vapor/tests/e2e_pty_rotation.rs` has its own harness that runs up to two per CPU at once. Add a test there as a plain `fn real_pty_...()` named in `trials!`, not `#[test]`; the harness refuses to run otherwise. Wait-bound tests elsewhere belong in that file or a harness like it, not in a binary that runs one test per CPU.
   - Keep `vapor-proto`, `vapor-core`, and `vapor-vt` **zero-I/O** with near-zero dependencies so incremental checks stay under **1 second**.
   - Heavy formal checks (**TLA+ TLC**, **Lean 4**, and **Kani**) run in parallel GitHub Actions Linux CI jobs and must never slow local iteration.
3. **Stable Rust only:**
   Avoid nightly-only compiler plugins (such as Flux or Verus) so any contributor can run `cargo test` on standard stable Rust. Use Rust newtypes and enums ("parse, don't validate": `BasisPoints`, `LeaseToken`, `SwapEpoch`, `RotationPhase`) to enforce invariants at compile time.
4. **Regression-first bug fixes:**
   Every bug fix in `vapor-core`, `vapor-vt`, `vapor-providers`, `vapor-app-core`, `vapor-store`, `vapor-tui`, or `vapord` must add a failing regression test (or a pinned `vapor-sim` DST seed) before applying the fix.
5. **Public product hygiene:**
   Keep `vaportown/vapor` general-purpose and free of personal or private machine references. Never read or log auth tokens or secrets.

---

## Writing and documentation standards (`WRITING.md` & `STYLE.md`)

Use the [Vapor README guide](https://github.com/vaportown/.github/blob/main/README_GUIDELINES.md#keep-readmes-and-vaportown-aligned) for the opening and first example. Keep a copyable [Ask your agent](https://github.com/vaportown/.github/blob/main/DOCUMENTATION_GUIDELINES.md#offer-a-copyable-agent-prompt) request beside the manual setup steps. After a shared section changes, [update the website from the merged README](https://github.com/vaportown/vaportown/blob/main/docs/engineering/content-review.md#update-a-developer-guide).

All coding and writing agents must read and obey synced [`WRITING.md`](WRITING.md) and [`STYLE.md`](STYLE.md) (canonical source in `vaportown/.github`) before touching any copy, `README.md`, `docs/*.md`, CLI help or error strings, or TUI labels:

- **Builder-to-builder register:** Lead with the user's capability in concrete developer English, state the mechanism that makes it true in one sentence, and show an executable command or representative output immediately.
- **Punctuation and casing:** Zero em dashes (`U+2014`) in authored prose, Oxford comma everywhere (`Claude Code, Codex, and Antigravity`), sentence case for headings, UI labels, and table headers, and zero exclamation marks or all-caps emphasis.
- **Banned lexicon:** Never use AI-slop vocabulary (*delve, seamless, robust, powerful, unlock, empower, elevate, landscape, harness* as a verb, *battle-tested, first-class*), filler intensifiers (*simply, just, easily, effortlessly, cleanly, genuinely, really*), self-grading adjectives (*calm, honest, plain, clear, real, checked, lightweight, thoughtful*), or PR-diff markers (*now, no longer, still, existing, formerly, v0.2*) outside changelogs.
- **Backstage vs. frontstage:** Keep internal TLA+, Lean 4, and protocol identifiers (`NoStaleOriginalStop`, `OSC 7501`, `PoolLease`, `SwapEpoch`) inside `## Verification & architecture` or `specs/`, never in README hero openings or top-level feature bullets.
- **Canonical names and URLs:** Write `Vapor` for the product suite (`vaportown` is the GitHub org; `vapor.town` is the domain). Point every repository and raw asset URL to `vaportown/*` (never `hraness/*`).

### Public content and research

Before planning public guides, articles, comparisons, or marketing copy, read the [Vapor editorial guide](https://github.com/vaportown/vaportown/blob/main/docs/editorial/guide.md). Apply it to the README and docs here as well.

- Start with the decision the reader needs to make. Run fresh Ahrefs Keywords Explorer research for that market. Inspect actual search results and check Google Search Console when our pages have relevant impressions. Record the date, query, intent, coverage, and limits of the evidence in a private brief. If data is missing, say so in the brief and leave estimates out.
- Treat names in a request as examples. Include the closest alternatives, a built-in or manual approach, and cases where another product is the better fit. Compare the same operation on each. Separate what you tested from what the vendor documents.
- Map each need to a destination. Update the best page for a shared intent. Give a different decision its own guide, comparison, or working tool when a reader could use it independently. Link the pages where the next decision arises.
- Open with a reproducible situation and show the input, outcome, and one case that changes the outcome. Identify the relevant release. Distinguish a source build, a passing test, and a downloadable product. Replace stale incidents with small public fixtures. Never use a resolved bug as evidence of a current limitation.
- Exercise published commands with disposable fixtures and verify the expected output. For commands that need hardware, credentials, or authorization you lack, state what you could verify. Check both fresh and returning users, including a second terminal when a service stays in the foreground. Verify the rendered text, source version, and links. Link to public primary sources beside the claims they support. Keep private notes, raw search data, and private Field examples out of public repositories.

---

## Names and required behaviour (`vapor-spec`)

- [`vaportown/vapor-spec`](https://github.com/vaportown/vapor-spec) defines the name of each Vapor concept and the behaviour each product must show. `.spec/` pins one commit of it, and `.spec/repo.json` lists the components this repository implements: core, tui, plugins, trail, forum, ui, and trail-ui. Use the glossary's words in new code, interface text, and documents: a harness is one AI subscription set up on a machine, a session is one conversation with a harness, a trail is the portable record of a session, and fuel is the normalized cost.
- Cite the statement a change implements or tests with a marker comment. The vapor-spec README shows the form. Run `cumulus spec show trail.identity.one-per-session` to read the pinned rule for a session’s trail.
- With a trusted vapor-spec clone beside this repository, run `cumulus spec check --verify-pin ../vapor-spec --diff-base origin/main`. It compares `.spec/index.json` with the index at the commit in `.spec/lock.json`. A local checksum alone can miss a change to the commit.
- CI runs the spec check on every pull request, in the `changes` job that `Required` depends on. It fails when a change adds a use of a name the glossary retired (the counts in `.spec/ledger.json` may only fall), cites a statement that does not exist, or edits the pinned copy. Before pushing, run `VAPOR_SPEC_REQUIRE_LEDGER=true VAPOR_SPEC_DIR=../vapor-spec sh ../vapor-spec/tool/ci-check.sh origin/main` with the trusted clone. This gate runs the checker from the pinned commit. Stage the changed files and run `cumulus spec ledger --tighten` to record newly verified statements and lower counts. Review the ledger diff. CI rejects a missing gain or the removal of a verified statement from the base ledger.
- Never edit `.spec/index.json` or `.spec/lock.json` by hand, and never raise a count in `.spec/ledger.json`. An exception in `.spec/repo.json` needs a reason a reviewer would accept. The exceptions for `crates/`, `scripts/`, `proofs/`, the TLA+ models and their trace validator, and the example plugins end when the rename plan reaches their identifiers and wire names; documents stay counted.

---

## Verification & architecture

### Replacing an implementation

Run `python3 -IB specs/observe.py plan --base origin/main` to find [recorded behaviors](specs/README.md#compare-observations-for-a-rule). Run the relevant rules against the change. For an optimization, hold the answers and observer fixed. When either changes, show the smallest input that distinguishes the answers and have the reviewer examine the change separately.

Compare the old and proposed code on the same inputs. Include the caller's output, side effects, and recovery after an error. For a bug fix, name the case where the results should differ. Try a deliberately wrong implementation to see whether the check catches it. Keep the smallest independent test that would catch the mistake again.

Measure the cost that motivated the change. For a dependency, compare the same target and features with `cargo tree --locked --edges normal,build` and measure the shipped artifact separately. A smaller graph can save build work even when the linker discarded the code. Include the cost of any new maintenance or checks in the decision. Keep the simpler implementation when the benefit falls within measurement noise.

The Lean CI job also runs `python3 -I proofs/check-routing-coverage.py` for ranking, leases, rotation, exclusive slots, health, fuel forecasts, and Mission routing. Install the matching tools with `rustup component add llvm-tools-preview`. The check flags unexecuted mapped lines outside the unit test modules, except lone closing braces. Keep assertions about the result even when the line already runs.

### Checks by crate

| Crate / directory | Required verification | Explicitly out of scope |
| :--- | :--- | :--- |
| **`vapor-core`** | Rust newtypes + **`proptest` PBT** + **`vapor-sim` DST** + **TLA+** (when changing `InPlaceRotation` / `PoolLease` protocol) + **Lean 4** (`proofs/check.sh`: kernel axiom audit + differential `proptest` parity against `vapor-proofs-oracle` when changing `ranking.rs` or `lease.rs`) | None |
| **`vapor-vt`** | Rust types + **`proptest` PBT** (arbitrary byte-chunk invariance) + **Kani** (bounded memory, index, and panic freedom on untrusted terminal bytes) | TLA+, Lean 4 |
| **`vapor-app-core`** | Presenter, slot-advice, worktree folding, and QuickJS-NG TypeScript lens tests + UniFFI C-ABI checks | Lean 4, Kani |
| **`vapor-store`** | SQLite WAL, FTS5, vector index, Ed25519 `.vpkg` bundle verification, and outbox/sync unit tests | Lean 4, Kani |
| **`vapor-search`** | `search.db` schema, seeding, and rebuild tests + **`proptest` PBT** (following the log equals a rebuild; query, identifier, and document id parsers) + ranking unit tests + the `/v1/forum/search` byte fixture in `vapord` | Lean 4, Kani |
| **`vapor-providers`** | Unit fixtures + **`proptest` PBT** on parsers (`agy`, Codex rollout, and Claude transcripts) + live-PTY E2E | TLA+, Lean 4, Kani |
| **`vapor-tui`** | Headless `ratatui::TestBackend` snapshots + **`proptest` PBT** (resize, fuzz, and key-sequence crash freedom, Kitty APC chunking, OSC 8 safety) + **DST chaos snapshots** in `vapor-sim` | **No TLA+, Lean 4, or Kani** (high-velocity visual UI; CBMC chokes on floats and UI crates) |
| **`vapord`** | Loopback HTTP/WS + Unix-socket integration tests + `PoolLedger::verify_invariants()` + `vapor-plugin-host` tests | Lean 4, Kani |
| **`vapor`** | CLI parser unit tests + live-PTY end-to-end swap tests (`portable-pty` + mock CLIs) | Lean 4, Kani |
| **`vapor-view`** | Seeded network simulation in virtual time (`tests/simulation.rs`, with a loopback TURN server and NAT models) + **`proptest` PBT** on every parser + the wire fixture `fixtures/view-v1.json`. The WebRTC peer simulations, the TURN client's server-input PBT over UDP, TCP, and TLS, and `view_loopback_ms_p50` live in the test-only crate `vapor-view-peers`: macOS runs them with the system crypto; Linux runs them with test-only crypto in their own job (`scripts/check-view-peers.sh`, budget `view_peer_tests_ms`), and the timed workspace run excludes the crate | TLA+, Lean 4, Kani |
| **`vapor-os`** | Home of platform conditionals (`cfg(unix)`, `cfg(target_os = ...)`, and the like): `scripts/check-platform-cfg.py` fails when another file gains one, and `scripts/platform-ledger.json` holds the counts that may only fall. A unit test per interface (`paths`, `private_file`, `process` and its watchdog, `sandbox` profiles), where a platform with no answer returns `None` or an `Unsupported` error, never a guess. `crates/vapord/tests/native_helper.rs` runs a helper under the plugin sandbox | TLA+, Lean 4, Kani |
| **`vapor-kernel`** | Zero I/O (`#![forbid(unsafe_code)]`; no clock, randomness, environment, or file; time comes in as `Now`) + one scenario test per rule of the mission actor, and a mutation check (`every_rule_turned_off_fails_some_scenario`) that turns each `Rule` off alone and requires some scenario to fail; add a `Rule` and its scenario together + an interleaving test (prepare, any other operation, commit, for every pair) + **`proptest` PBT** (grant containment is a partial order, `meet` stays within both sides, random operations over two missions keep the invariants listed in the doc). + a seeded simulation in `vapor-sim` (`src/kernel`, tests in `tests/kernel_sim`): every transaction interleaved, a crash before and after each kind of transaction with recovery from the stored rows, faulty executors, two clocks, and twenty-five rules each turned off and caught by a named invariant at a pinned seed (fourteen in the timed run, eleven in the release run); the same seed gives the same trace, and the release run validates traces with `specs/validate_trace.py`, a Python restatement of the mission models. The simulator uses the in-memory tables. The shadow migration and replay checks run separately against a real, temporary SQLite store. See [`docs/mission-actor.md`](docs/mission-actor.md) | Lean 4, Kani |
| **`vapor-device`** | Zero-I/O decoder and checks for the device group's signed versions: **`proptest` PBT** on the decoder (round trip both ways, any changed byte fails or changes what is signed, no input panics) + the shared fixture `crates/vapor-proto/fixtures/group-v1.json` (generated by the crate's tests, pinned by SHA-256, and read by the relay's repository) + a mutation check that turns each decoder and verifier rule off in turn and requires some fixture case to notice | Lean 4, Kani |
| **`vapor-sim`** | Seeded DST (`FaultConfig::aggressive()`, determinism check, and `specs/validate_trace.py` trace validation against TLA+) | None |

### Verifiers evaluated and not adopted

**Anneal** ([`google/anneal`](https://github.com/google/anneal)), evaluated on 2026-12-09 at `anneal-v0.2.0-alpha.16`. Not adopted in any Vapor repository. Do not add Anneal jobs, specs, or proof modules until the revisit conditions below hold.

- **What it would offer.** Anneal proves properties of the compiled MIR of Rust functions against Lean 4 specifications. Today, `proofs/check.sh` tests `proofs/` against `ranking.rs` and `lease.rs` empirically with differential `proptest` runs over `vapor-proofs-oracle`. Anneal would replace that empirical bridge with universal proofs on the compiled Rust.
- **Why not today.** Its main target is `unsafe` code, and these crates contain none. Profile v1 admits only scalars and fieldless enums (no structs, references, `String`, `Vec`, `Option`, or floats), and experimental Profile v2 does not admit `String`, so every ranking and lease entry point is refused: each takes a reference to a struct with `String` fields (the `vapor-proto` record types, or `PoolLedger`). Whole-crate checks refuse crates with normal dependencies (`vapor-core` depends on `serde`). It runs only on `x86_64-unknown-linux-gnu` from a Nix-built pinned toolchain, and its authors state that alpha results are not a production guarantee. It checks sequential functions, so it does not replace TLA+, DST, PBT, or Kani.
- **Revisit when** Anneal reaches its Stage 1 milestone ([`google/anneal#27`](https://github.com/google/anneal/issues/27)), admits `String` and references to structs that hold it, and verifies selected functions in crates with ordinary Cargo dependencies. The first target then is replacing the hand-written Lean models of `rank_key` and lease conservation with proofs about the Rust itself, in a path-gated Linux CI job.

**Dafny** ([`dafny-lang/dafny`](https://github.com/dafny-lang/dafny)), evaluated on 2026-12-11. Not adopted in any Vapor repository. Do not add `.dfy` modules or a `.NET` and Z3 job.

- **What it would offer.** SMT-backed `requires` and `ensures` contracts discharge sequential proof search through Boogie and Z3 without manual tactic scripts. Its built-in `dafny audit` command also flags axiom escape hatches.
- **Why not today.** Code from `dafny translate rs` pulls in `dafny-runtime` wrappers and non-idiomatic types. Those wrappers conflict with near-zero-dependency builds in `vapor-proto` and `vapor-core` and with UniFFI in `vapor-app-core`. Used as a sidecar model beside handwritten Rust, Dafny keeps the restatement gap while adding `.NET`, Z3, and SMT quantifier timeouts. Vapor's Lean 4 modules skip Mathlib, compile a native differential oracle (`vapor-proofs-oracle`), and enforce kernel-only axioms in `VaporProofs/Audit.lean` (`proofs/check.sh`). Concurrency, crash recovery, and byte safety belong in TLA+, `vapor-sim`, and Kani.

---

## Crate ownership and parallel swarm rules

The workspace is structured with explicit crate boundaries so parallel agents can work simultaneously without merge conflicts:

- Freeze cross-crate contracts in `crates/vapor-proto/src/lib.rs` and `crates/vapor-core/src/contracts.rs` before fanning out parallel workers.
- Give each worker strictly disjoint crate and file ownership.
- Before committing, always run:
  ```bash
  bash scripts/verify-repo.sh
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
- `cargo test --workspace` does not run ignored tests, and the slow tests the timed CI run leaves out are ignored (or in the PTY harness's `LONG_RUN` list). After touching the daemon's plugins, probes, auto-claim, Rex client or HTTP API, PTY rotation, or the program engine, also run `bash scripts/long-tests.sh`, which runs every one of them. `scripts/verify-repo.sh` fails on an ignored test that no CI step runs, unless `scripts/check-ignored-tests.py` names it as run by hand, with its reason.
- A budget in `budgets.json` that names a `"crate"` is for a crate the timed workspace run leaves out (`vapor-view-peers`). `scripts/verify-repo.sh` fails if such a crate is not a workspace member, is named by two budgets, or is not tested by a `cargo test` command in its runner's script, and if `scripts/check-budgets.sh` leaves out any crate that no budget names.
- When touching `specs/` or `InPlaceRotation` transitions, also run `bash specs/check.sh`.
- When touching `proofs/` or ranking and lease math, also run `bash proofs/check.sh` (kernel-only axiom audit plus differential `proptest` parity against `vapor-core`).
- When touching `vapor-vt`, also run `cargo kani -p vapor-vt` when `kani` is available.

---

## The primer and `vapor guide`

Every session Vapor starts gives its agent the primer (`crates/vapor-providers/src/primer.md`), and the primer points at `vapor guide` (`crates/vapor/src/guide.md`). [`docs/agents.md`](docs/agents.md) describes both for people. Keep these rules when you change either text:

- **Generic for every person who runs Vapor.** Describe Vapor's own behaviour and commands, and tools a Vapor user may have installed (Vapor Browser, Vapor Trail). Never add rules for one project, one repository, one machine, or one person's workflow, including this repository's own rules. Project rules belong in that project's `AGENTS.md`.
- **Works with or without vapor-spec.** The guide may say what a `.spec/` folder means. It must not assume a project has one, or tell an agent to run a check it cannot find.
- **Only behaviour that ships.** Describe what the code in this commit does. A planned command or variable stays out until it exists.
- **Safe defaults.** Tell agents the choice that commits the person to nothing: `vapor land --no-merge` unless the person wants a merge, and ask before acting with the person's authority.
- **Short primer.** The primer goes into every session on every turn, so it stays near a hundred words (a test caps it at 110). Put detail in the guide.
- **The same text in every launch.** Fuel metering sets the primer's arguments aside by matching them exactly, so the primer must not vary per session. Per-session values belong in environment variables.
- **Writing rules.** Both texts follow `STYLE.md`, `WRITING.md`, and the vapor-spec glossary, and use command names exactly as the CLI spells them.
- **Update the guide with the feature.** A change that adds, renames, or removes an agent-facing command, environment variable, or text Vapor types into a session updates `guide.md` in the same pull request.
- **Never write into projects or client settings.** The primer reaches each client through its own channel at launch: `--append-system-prompt` for Claude Code, `developer_instructions` for Codex, and an `--add-dir` folder under `~/.local/state/vapor/primer/` for Antigravity. When an owner sets their own value, keep it.

## Delivering work to the owner

Deliver pages, reports, charts, screenshots and interactive tools to the owner through Vapor Forum in the intended project. Include the report or a readable summary in the post. Link to any artifact that the recipient can open. Return the verified thread and post references in chat, with a working link when available. If Forum or an attachment is unavailable, give the actual file location and state what reached Forum. Use Claude Artifacts, ChatGPT Sites or external publishing only when the owner asks for that destination.

Confirm the host and project. Use the host's authenticated client to send `POST /v1/forum/posts?project=<project>` with the actual producer in `author_label` and the Markdown in `body_md`. Supply the existing `thread_id` for a reply. To start a thread, supply a `title` and omit `thread_id`. After an uncertain write, check the project snapshot for the thread title or ID, author, and exact body before retrying.

Read the post back with `vapor forum show post/<id> --json` on its host or `GET /v1/forum/snapshot?project=<project>`. Give the host, project, thread ID, and post ID alongside the [Forum page](vapor://workspace/page?id=forum&plugin_id=%40vapor%2Fforum). Where supported, `vapor files add <file>` keeps separate bytes on that host. Include the file name, file ID, and SHA-256 in the post.

## Landing pull requests

Claude Code, Codex, and Antigravity follow the same delivery workflow for changes to this repository. An implementation request includes a pull request and landing unless the requester limits publication or merging.

1. Run the checks above, commit the requested changes on a topic branch, push it, and open a draft pull request against `main`. Share the pull request link and the checks you ran.
2. Have another agent review the pushed commit. Fix blocking findings on the same branch and get review of the updated commit. Keep the pull request in draft with auto-merge off until review clears it. Use the `hold` label for an external prerequisite, such as a dependency or release window, and keep auto-merge off while that prerequisite is outstanding.
3. Mark the reviewed pull request ready and run `vapor land <number>` from its Vapor session. Vapor watches the required checks and queues the squash merge. Fix a reported failure and push to the same branch so Vapor follows the new commit. Keep the pull request in draft while an updated commit needs review. If Vapor cannot watch the pull request, use `gh pr checks <number> --watch` and queue the squash merge with `gh pr merge <number> --auto --squash --match-head-commit <reviewed-sha>` after review.
4. Confirm the merge before reporting the change as landed. If a review, required check, or external prerequisite blocks the merge, report the pull request link and the blocker.

If GitHub rate limits GraphQL and neither watcher can read the checks, run `python3 scripts/watch-landing-checks.py --pr <number> --head <full-sha> --run <ci-run-id>`. Use the run ID from this pull request's CI workflow URL. This read-only REST fallback waits up to one hour for the exact commit's reported checks and statuses. Confirm review, required checks, and merge eligibility on the forge before landing.

---

## Review documentation with Cumulus

Use [Cumulus](https://github.com/vaportown/cumulus) 0.16 or later to compare the spec pin and find passages that need review in the README, manuals, and agent guide. Install the native CLI with `brew install vaportown/tap/cumulus`. Run these commands from this directory, replacing `origin/main` with the pull request base if it differs.

<!-- watch[review.passages] -->
```sh
cumulus affected --since origin/main --selectors
cumulus test
python3 -IB scripts/check-journey-claims.py
python3 -IB scripts/check-readme-claims.py
cumulus coverage --since origin/main --fail-on-loss --fail-on-exclusion --candidates
cumulus check --require-reviews --since origin/main --summary
```

<!-- claim[review.passages] -->
Keep edits to `vlint.journeys.json` in the [journey cases](scripts/fixtures/terminal-journey-mutations.json). The script runs each edit with `cumulus probe` so the growing map has a separate scan budget for each case.

<!-- claim[review.passages] -->
Keep README passage edits in the [README cases](scripts/fixtures/readme-mutations.json). The README script runs `cumulus test` with a separate scan budget and a temporary copy of the tracked documents, including staged and unstaged edits. Keep source checks in `cumulus.tests.json`. Run all three edit checks before recording a review.

<!-- claim[review.passages] -->
Start with `affected` to include edited passages and reviews that have come due. Add `--changes-only` to isolate changed sources and their dependents. A review can have no source findings when only the wording changes. The required check can fail on a missing or expired review outside your diff.

<!-- watch[review.passages] -->
Stage new Markdown files before comparing coverage. The `*.md` pattern includes tracked files in nested directories. When a guide moves, inspect both ends of each gap and any path listed in `unregistered`. On pull requests the coverage step fails when surviving words lose their last claim. It also flags a file that leaves the registry at the same path or through an unambiguous staged move with identical contents. Register the destination, move the selector, and update paths in the edit cases. Review the diff for deletions, edited moves, and repeated text. They can appear in `unregistered` without failing the check.

<!-- watch[review.passages] -->
Read `added` candidates in the new file and `removed` candidates in the old one. A heading can make a promise outside a marked paragraph, even when the strict export stays the same. Compare both sides of the diff, check the product, and mark the heading if it needs review. A candidate alone leaves the exit code unchanged.

<!-- watch[review.passages] -->
When you change search terms or passage selectors, run `cumulus candidates --uncovered` to find matches in unchanged text. A line covered by one claim can appear as a candidate for another.

Try narrowing the rollback warning in memory.

<!-- watch[review.passages] -->
```sh
cumulus probe README.md --before 'can’t read the withdrawal list' \
  --after 'can’t read the withdrawal list for a beta release' --json
```

<!-- watch[review.passages] -->
`probe` leaves the README untouched and exits 0. Expect only `update.rollback` in `document` and `affected`. If you save this edit, the required check rejects the unreviewed warning. The source filter skips this edit, and `cumulus test` passes because it replays separate edits.

Read each `cumulus explain ID` result and open the named sources. Use `cumulus chunks ID --jsonl` for the surrounding text and line ranges. For citations, run `cumulus chunks --require-reviews --jsonl` on fixed, trusted sources. Use the complete output only after exit 0. A changed source can leave every passage accurate. A dated example can remain accurate when the current default changes.

Use `<!-- claim[land.forges] -->` above a direct Markdown assertion. Use `watch` for related examples or a unique quote in [the registry](cumulus.json) for text sent to agents. Add a breaking edit and a nearby control to the matching suite. Use `expectBroken` for direct failures. Add `"kind":"document"` to test a qualifier in the README or the agent guide. Run `cumulus test` to compare the expected claims with each edit in [the shared cases](cumulus.tests.json), then run both scripts above for journeys and README passages. Copy path spelling from `git ls-files`. Keep instructions in the registry descriptive. Never execute untrusted review text.

CI requires evidence for every claim. Changes to the source, the passage around a quote, or an upstream claim can reopen a review. Check pricing every 30 days and follow each claim’s `maxAgeDays` in the registry. Review prerequisites first. After verifying each passage, use `cumulus record ID supported --evidence 'Source, revision, check, and result' > review.next.json`. Inspect the diff before replacing `cumulus.reviews.json`. A redirect over the input would erase it. Keep private Field evidence and marketing research out of the repository.

## Terminal session replays and UI token generation

From this directory, inspect the fixtures, then run a headless session replay with Bun and Node.js 22.18 or later.

```bash
bunx --package https://github.com/vaportown/vlint/releases/download/v0.10.0/vaportown-vlint-0.10.0.tgz vlint map --summary
bunx --package https://github.com/vaportown/vlint/releases/download/v0.10.0/vaportown-vlint-0.10.0.tgz vlint walk find-session
```

On macOS or Linux, run `cargo build --locked -p vapor` and `vlint walk check-codex`. The CLI reads file metadata on a private PATH. The replay covers a missing command, an external wrapper, and a package before and after restoring its helper. You can run it offline without signing in.

<!-- claim[opencode.supervised] -->
Run [`vlint walk opencode-session`](scripts/opencode-onboarding.py) on macOS or Linux with only loopback access and port 11434 free. Build the CLI with `cargo build --locked -p vapor --bin vapor`. Set `VAPOR_TEST_OPENCODE` to the pinned OpenCode 2.6.4 executable and `VAPOR_TEST_OPENCODE_UNIT` to the test binary printed by `cargo test --locked -p vapor --lib --no-run`. The temporary home blocks desktop launches. Check blank answers at the source and checkout prompts, one installed model, and Auto with a ready OpenRouter connection. Check the chooser and the two direct app requests with a replaced folder, an active request and a pending charge. The CLI tests exercise the acknowledgement with a temporary script. On Windows, `vlint walk renew-terminal-session` checks that attempts to start OpenCode name the supported hosts and leave the profile absent. The bundled benchmarks remain available.

On macOS with Xcode 16 or later, run `cargo build --locked -p vapor -p vapord` and `vlint walk use-agent-sdk`. The Swift replay uses a private socket and scripted clients. It opens no windows and needs no sign-in or model download.

Use `vlint walk expand-browser-tab` on any terminal platform to check a local page preview, zoom, pan and recovery after navigation. The walkthrough supplies a synthetic JPEG and Browser replies. It requires no desktop window or live credentials. A real preview needs the person's local Vapor Browser. It does not qualify WebRTC or remote input.

Use synthetic content when recording a terminal. An active client withdraws a stale preview on its next update. It cannot erase terminal recordings, scrollback, or pixels while the process is suspended.

Use `vlint walk pin-browser-tab` on any terminal platform to inspect the Browser tab at 42 and 136 columns. The receipt comes from `vlint walk pin-browser-session`. Run that replay on macOS with `VAPOR_BROWSER_CORE` pointing to a matching build of `VaporBrowserCore.swiftmodule` and `libVaporBrowserCore.a`. Put `vapor`, `vapord` and `vapor-plugin-host` in `target/debug` or set `VAPOR_TERMINAL_BINARIES` to their directory. The replay uses a private Unix socket and a synthetic Browser reply. It checks the pin, ordering and manual unpin without opening a page or authorizing input.

On a Mac, use the pinned command above with `walk verify-embedded-browser` for the core WebRTC test. Allow local UDP sockets. Disposable keys and a synthetic H.264 frame exercise both loopback and paired packet transport. Other systems check only that the transport refuses to start. This test does not open a Browser window or establish consent on a physical device.

For a native terminal on macOS, Linux or Windows, run `cargo build --locked -p vapor -p vapor-plugin-host` and `vlint walk launch-terminal`. To check an extracted package, set `VAPOR_TERMINAL_BINARIES` to its directory. The fixture needs a PTY or ConPTY and private loopback access. It clears inherited credentials and uses a disposable home. Windows CI runs the same fixture against its extracted preview.

Run `vlint walk renew-terminal-session` on an isolated Mac, Linux machine or Windows runner with port 7845 free. Set `VAPOR_TERMINAL_BINARIES` to a directory containing the CLI, daemon, plugin host and pinned Trail reader. Build the synthetic client with `cargo build --locked -p vapord --example qualify_session_reader` or set `VAPOR_TERMINAL_QUALIFIER` to its executable. The replay uses a disposable profile. It checks authorization, withdrawal, restart and the wrapped client in a real PTY or ConPTY. Windows CI also checks the local token and library locks under a private profile.

To read a complete mixed reply in the terminal, run `cargo run --locked -p vapord --example qualify_session_reader -- /path/to/vapor --mixed-reply` on an isolated test machine with port 7845 free. The test creates its own home and loopback listener. It opens the full caption, narrows the window, checks that Escape returns to the original passage, and saves the selected PDF. The recorded case checks the synthetic response without a native reader. For the packaged case, place the built qualifier beside the extracted CLI and its pinned Trail executable. Run `./qualify_session_reader.exe ./vapor.exe --native-mixed` on Windows. This also checks the real local router and reader, rejects a wrong token, and withdraws the source after the save. The Linux release check in `scripts/test-prompt-history-package.py` verifies the same response with the packaged host and Trail inside a separate loopback-only network namespace.

Use `vlint walk preview-paired-file` to exercise the opt-in paired reader and the local preview source. The replay uses disposable host state and synthetic device grants. It needs neither a signed app nor a physical device. The release binaries keep their existing feature selection.

The session replay uses the shipping key handler and renderer. It saves SVG cell grids under `.vlint/walks/`. For a group, replace `walk find-session` with `walk find-session terminal-pointer steer-mission` to check the compact view, grid reflow, pointer selection, and Mission reader. The runner executes a shared command once and checks each requested goal against its own steps.

Replay `vlint walk find-session` headlessly with the pinned package above. Compare the six invoice checkpoints with the Mac app’s `session-work-windows` journey. Keep `crates/vapor-tui/tests/documents/session-windows.json` identical to [the shared example](https://github.com/vaportown/vapor-spec/blob/20404009c2fb3b69fce894685b76d9c315a86279/fixtures/session-grid/windows.json). Each checkpoint sees only the events up to its minute. Look for the original unsent draft after the narrow stop confirmation and the unconfirmed print closure. Use `a` to show Archive and `.` for Unarchive. The replay uses synthetic data and needs no host, display or dedicated runner.

Run `cargo test --locked -p vapor --lib session_marks::` for the private file, competing terminals and host receipts. Only the local person can use these controls. A Stop receipt leaves the session visible. A close needs a separate confirmation for the same session and its pane.

Use the headless `vlint walk keyboard-focus find-session read-forum steer-mission` replay to switch between a session and Notes with v. Compare the buttons and keyboard shortcuts at 30, 54 and 128 columns. Try a click queued before a reply or note editor appears. Type x and s in a reply, then press Esc to restore the attachment controls. Open Links from a focused Forum and check that i leaves Back available. These tests use synthetic sessions and require no display or microphone.

At 30 columns and eight rows, use `keyboard-focus` to check ? Keys and v in both a session and a Mission. In `find-session`, press Space then b in Links and verify the original reading position. Expand a middle chapter, follow both arrows and return. Tab then x opens the selected turn.

Run `vlint walk find-session` to edit page two of a saved PDF in Links. At 30 columns, press e, change the Markdown, then press Ctrl-S to review and Enter to save. Check that the reader stays on page two. After a lost reply, press r to check what the host saved. A conflicting revision leaves the draft visible until Ctrl-D discards it and reloads the link.

In the headless `find-session` replay, open the last diagram with m. At 30 columns, check the retry after a lost preview, the Kitty pixels, and the Unicode fallback. Esc returns to the same reply at 110 columns. Withdrawing the reply clears the diagram.

Use the headless `vlint walk find-session` replay to compare same-name meetings in All notes at 30 columns. Press d for Details, widen to 128 columns, then press Esc to return to the same passage. Check the original session, times in UTC and recovery after the host returns another session’s note. The synthetic fixture uses no microphone.

Replay `find-session` and `steer-mission` headlessly to rename tabs with v and F2. At 30 columns, paste and correct a title. At 128 columns, review a concurrent rename and confirm that a lost response leads to a read before another save. On a Mission, collapse the renamed tab, reopen it, and close the last tab to check that + Apps remains available.

In `vlint walk steer-mission`, press s to open the session from the newest pass, then b to return to the same place in the Mission. Press c for the separate discussion. Use Esc to keep a draft before switching. The 30- and 128-column fixtures share IDs across hosts, replace a wrapper before a click, then recover with r and a fresh selection. This replay runs headlessly with synthetic records. Use `cargo test -p vapor --lib mission_panel::tests::pass_pages` to check how the terminal reads the first pass ID.

Open the `find-session` replay for queued, cancelled, refused and submitted links. Run `cargo test -p vapor-tui --lib a_terminal_paste` for real terminal events and `python3 scripts/test-session-approval.py target/debug` for delivery and saved records. The latter uses a disposable home, Unix socket and synthetic PTY. It never changes the installed host.

Use the headless `read-forum` and `steer-mission` replays to cycle saved citations with F7, open one with l or a click, and press b to return to the same passage. Check Back after a lost read, page two of a saved PDF at 30 columns and a replaced Mission result while the PDF is loading.

In the headless `vlint walk read-forum` replay, focus the Forum panel with v and press f on an illustrated thread or search match. Check the description at 30 columns and the full drawing at 128. F7 cycles the saved citations. Press l to read one and b to return to the same passage. Tab shows the source without active citations. Esc returns to the pinned passage. Check that replacing the page cancels a queued click and withdrawing panel access closes both readers.

Use the headless `find-session` replay to check F7 steering, a lost receipt, and a refused correction at 32 columns. After queuing a follow-up, press Down to add another. Use Up and Down on receipts, Enter to check one, Ctrl+X to cancel it, and F6 to return to the saved draft. The arrows move the caret while editing.

Build `vapor` and `vapord` on macOS or Linux and run `vlint walk nearby-file-source`. A private wrapper imports a document and image. The host serves each exact selection and rejects another session or digest. Linux package CI exercises `vapor files preview --stdin` inside an isolated network namespace. The native clients separately verify the encrypted nearby connection.

Use `vlint walk review-session-app` for a proposed design, local installation, and interrupted pin. Replay `vlint walk propose-session-app` on macOS or Linux with a staged CLI and daemon. Set `VAPOR_TERMINAL_BINARIES` to their directory if outside `target/debug`. It enrolls a synthetic wrapper on a temporary Unix socket and uses a synthetic installation ID. The terminal replay uses a real private SQLite library.

For an illustrated Forum page, run `vlint walk publish-forum-page read-forum` on macOS or Linux after building the host and CLI. Set `VAPOR_FORUM_BINARIES` to use a release directory. A disposable wrapper posts a page, retries after a lost acknowledgement and pins the thread separately. The reader verifies the local PNG and saved Markdown. Both platforms exercise text search. The macOS replay also tests search by meaning with synthetic vectors. These checks use a temporary Unix socket and need no display or model.

Inside an enrolled session, `vapor panel read` supplies the exact `host_id`, `kind` and `id` for the `subject` object. Send `vapor forum post --json-stdin` that subject, the session's `project`, a fresh 32-character lowercase hexadecimal `request_id`, `body_md` and either a new `title` or an existing `thread_id`. Keep the JSON within 16 KiB. After a lost acknowledgement retry the identical request. Use a fresh ID for an update or reply. To pin, add a Forum tab targeting the returned `thread_id` to the current revision with `vapor panel set --json-stdin`. Read a post again with `vapor forum show post/<id>`.

For saved Music projects, set `VAPOR_MUSIC_PACKAGE` to an installed `vapor-music` 2.15.0 package and run `vlint walk keep-music-takes` on macOS or Linux with Node.js. Build `vapor` and `vapord` first, or set `VAPOR_MUSIC_BINARIES` to a release directory. The replay uses a temporary Unix socket, a synthetic wrapper, the SDK and offline WAV renders. The [terminal guide](crates/vapor-tui/AGENTS.md) covers selection and export.

Use `vlint walk browse-directory` for a separate, read-only folder visit. It runs headlessly with synthetic data. Run `cargo test -p vapor-os --lib import_file::directory`, `cargo test -p vapord --lib files::tests::visit` and `cargo test -p vapor --lib file_cli::directory` on macOS or Linux to check traversal, local caller identity and the picker’s private pipes. The last test uses a temporary loopback listener. Use no personal folders or installed daemon for these tests.

Only the person at this computer can run `vapor tui --directory`. The working directory is the explicit selection. A native picker can launch `vapor files directory --stdin` with that directory as its working directory and two private pipes. Pin the expected local host with `VAPOR_DIRECTORY_HOST_ID` and the selected directory with `VAPOR_DIRECTORY_ROOT_ID` in decimal `device:inode` form. Both checks only restrict the selection. The host advertises `files-directory-person-v1` and checks the caller before and after each read. Neither command accepts a path. A session, a saved file or a remote request cannot select a directory.

Exchange one UTF-8 JSON object per line. Send `{"op":"open"}` once. A page has a folder handle, its parent or null, a display name, up to 16 entries, an optional next cursor and a limit indicator. Send `list` with that folder’s handle and optional `after` cursor, `read` with a file handle and zero-based block index, or `check` with a visible handle. File entries include the byte count, MIME type and SHA-256. Each read returns up to 256 KiB in standard Base64. Check the handle again while displaying a preview. On `unavailable`, timeout, closed pipes or a lost invitation, clear the preview and discard all handles. Send `close` to finish. The local handles never identify a path to a paired device.

Each visit lasts up to 30 minutes or 4,096 requests. A read has five seconds. The reader scans at most 128 entries and 16 MiB per directory, retaining up to 512 nodes across eight levels. It accepts screened UTF-8 text, Markdown, JSON and still PNG files up to 4 MiB. The preview omits hidden names, ambiguous names, links and special files. A visit leaves the originals in place and adds nothing to the Files library or sync.

Build `vapor` and `vapord` on macOS or Linux and run `python3 scripts/test-session-steering.py target/debug`. A private host, a real wrapper and a scripted Codex client check the selected turn, a lost receipt, replacement and an approval. The fixture uses a temporary home and Unix sockets. No login or model is needed.

For the local tool count in `find-session`, run `cargo test -p vapor --lib --no-run` and use the printed test executable in `python3 scripts/test-session-steering.py target/debug --activity-probe <executable>`. The synthetic terminal checks tied tool starts, a missing turn and a replacement without sending input. Only a selected local Codex client that writes its own private rollout can show a count. Other sessions keep their activity label.

<!-- watch[mission.keep] -->
Replay `vlint walk keep-session` with the debug binaries and staged Trail on macOS or Linux. A temporary home, local socket, scripted harness and wrapper cover Keep, a stale selection, one queued prompt and receipt recovery after a daemon restart. The journey runs headlessly without a provider login.

<!-- watch[mission.limits] -->
To test a lower hourly limit on macOS or Linux, run `cargo build --locked -p vapor -p vapord --features vapord/mission-limit-preview` and stage Trail in `target/debug`. Run `vlint walk mission-limits`. The script enables editing only in a temporary home. It checks a stale preview, a discarded proposal, and an approved limit across two restarts. No display or provider login is needed.

The `find-session` and `steer-mission` replays cover opening earlier turns, saving attachments, and switching Mission drafts after a lost reply. Both run headlessly with synthetic data.

- Use `cargo test -p vapor-tui --test session_journey <test>` or `cargo test -p vapor-tui --test tui_render <test>` for a focused edit. The terminal journeys share one Cargo invocation across both targets. The tests check capture names against `vlint.journeys.json`. They build SVGs only when `VLINT_WALK_DIR` or its fallback `RA_WALK_DIR` is set.
- Keep shortcut labels in the same order as the available actions. Use the shared terminal shortcut renderer and register pointer targets where the labels are drawn. Escape returns from a detail or editor. The workspace quits with q. A narrow window must keep the primary action and recovery visible.
- Replay `vlint walk start-session`, `inspect-pool`, `read-compact-projects`, and `edit-long-prompt` for setup and editing. Use `read-forum`, `inspect-workflow`, and `review-sessions` for Forum cards, withdrawn links, and scoped reader access. Each captured state needs a separate assertion for the effect of its command.
- Replay `vlint walk continue-after-limit` on macOS or Linux with local PTYs and Perl. Synthetic clients exercise the session wrapper without a display, provider login, or dedicated runner.
- Replay terminal voice review and microphone recovery with the same pinned command and `vlint walk dictate-prompt` (recorder events are synthetic and require no physical microphone).
- Replay every terminal voice state (`/voice`, the Space hold warmup, Starting, Listening, Finishing, Paused, and Failed) at 80, 60, and 30 columns with `vlint walk terminal-voice`.
- Replay custom badge, menu action, and lens-disable recovery with `vlint walk session-lens`.
- Replay approved plugin page discovery and removal with `vlint walk workspace-pages`, and replay mouse selection, compact back navigation, contextual actions, and draft paste with `vlint walk terminal-pointer` (both run headlessly against synthetic sessions and extension metadata).
- Workspace palette and font tokens live in `specs/ui/theme.toml`; responsive dimensions, named extension slots, and workspace shortcuts live in `specs/ui/workspace.spec.yaml`. Run `python3 scripts/generate-surface.py` (Python 3.11+) after editing either file. `scripts/verify-repo.sh` checks that generated Rust and Swift files (`VaporSurfaceTokens.swift`) match a fresh run.
- Run the signed ejection regression with `cargo test -p vapord --bin vapor-plugin-host ejected::tests`, which edits a synthetic built-in plugin source, syncs the signed bytes to a second store, approves its scopes there, and verifies the rendered slot. Linked daemons publish edits to `bonsai-namer/plugin.ts` or `forum/plugin.ts` on the next sync while keeping signing keys in private local state.
- Replay `vlint walk steer-mission` to inspect Mission detail, pause, and disconnected states on a compact terminal. Use `edit-draft-with-lens` and `view-plugin-canvas` for the composer and the plugin preview.
- Replay `vlint walk mission-lifecycle` after building both debug binaries and staging Trail. The journey runs the packaged CLI and daemon with isolated credentials, a synthetic provider, and a temporary socket. For a fuel stop, run `python3 scripts/test-mission-lifecycle.py --case fuel target/debug` and repeat with `--case lifecycle` on macOS or Linux. Check the stop request before and after final pricing and the single funded wake.
- Check the generated summaries in `find-session` with `python3 scripts/test-mission-lifecycle.py --case automatic` after staging the same debug binaries. The isolated provider and Unix socket exercise the host responses for the session list, chapters, the original reply and 32 diagrams. The terminal replay retries at 30 columns and checks the last diagram label at 110 columns.
- Run `python3 scripts/test-mission-lifecycle.py --case digest` on macOS or Linux to pause a session read as the next preview opens and its summary arrives. A private copy of the release runs the same Trail verifier after each pause. The chapter must remain available across both transitions. A change to the source must withdraw it.
- Replay `vlint walk trail-budget` against local debug binaries after running `cargo build -p vapor -p vapord` and `bash scripts/stage-trail.sh target/debug`. The synthetic Codex meter and private temporary daemon require a Unix socket. Each release runs the same journey against the packaged binaries.
- After meeting the two CLI prerequisites above, run the pinned command with `walk --all` to check every mapped goal. Distinct captures and steps without images appear separately in `map --summary`.
