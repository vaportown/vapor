# How Vapor clients share state

A session can be running on a Linux host while you read its progress on a Mac. The host's `vapord` owns the running session. A client can display that session without running a second copy of the coding agent.

Start on the machine running the agent. Compare the session ID you see there with the one you select on the paired device. A phone may have a saved row even while the host is asleep. Sending an answer needs a live connection to the host.

```sh
vapor daemon status
vapor sessions
```

The [installation guide](../README.md#install) lists the hosts you can run today. The [platform walkthrough](https://vapor.town/blog/cross-platform-rust) uses two subscriptions to show why the host makes the routing decision once.

## Follow a session into the client

Suppose you select a session whose tests are running. A new session starts, moving the selected one down a row. The client needs to keep the same conversation open. If it remembers only a row number, your next reply could go to the wrong place.

```mermaid
flowchart TD
    Host["vapord on the machine running the agent"]
    Live["Local connection or Cloud Relay"]
    Core["vapor-app-core"]
    Views["Session list and selected record"]
    Terminal["Terminal"]
    Apple["Apple clients"]
    Host <--> Live
    Live <--> Core
    Core --> Views
    Views -->|"Rust"| Terminal
    Views -->|"UniFFI"| Apple
```

1. The [client connection](../crates/vapor-app-core/src/network_session.rs) reads state over HTTP and receives events over a WebSocket. It associates a refresh with a generation and the sequence at the start of the read. A client can use those values to recognize a late response to an earlier refresh.
2. [`SessionBrowser`](../crates/vapor-app-core/src/presenter.rs) can select the record by ID. The same module groups sessions, filters a search, and folds related Git worktrees together. A new sort order can change a row's position without changing the selected ID.
3. The [terminal client](../crates/vapor-tui/) calls Rust directly. [Bindings](../crates/vapor-app-core/src/bindings.rs) expose the shared logic to the [Apple clients](https://github.com/vaportown/vapor-mac). Each client handles input and draws the result.

Run the selection test from the repository root. It exercises the presenter, worktree grouping, key handling, and C interface together.

```sh
cargo test -p vapor-app-core --lib session_browser_selection_stability_worktree_folding_keys_and_c_abi
```

### What changes when the window narrows

The [workspace specification](../specs/ui/workspace.spec.yaml) gives the regular layout a minimum width of 100 terminal columns or 620 points. A compact client can put the list and detail on separate screens. The selected session is the link between those screens.

The same file names the keyboard actions and the places a plugin can draw. Colors and fonts live in [the theme](../specs/ui/theme.toml). To check that the Rust and Swift definitions match those files, run the generator in check mode with Python 3.11 or later.

```sh
python3 scripts/generate-surface.py --check
```

## What depends on the device

A common interface does not give every machine the same hardware or installed models. Two examples show the boundaries.

- **Dictation.** On a Mac, the terminal asks Vapor for Mac to record and transcribe. The words enter the terminal prompt. Submitting the prompt is a separate action. See the [voice controls and recovery steps](voice.md).
- **Search.** The [local vector index](../crates/vapor-store/src/vectors.rs) can store a feature hash for a document before a local embedding service supplies a vector. The presence of an index entry alone cannot tell you that a model ran.

## Add a badge without taking over the row

A facet is data attached to a record under a namespace. A slot is a place to draw something. For example, a plugin can read the session's metadata and add a badge in `session.row.badges`. It can leave the title, selection, and context menu to the client.

The [composition code](../crates/vapor-app-core/src/ts_runtime.rs) accepts four ways to combine a plugin view with the default.

| Mode | Result |
| --- | --- |
| `Before` | Put the plugin view before the default view. |
| `After` | Keep the default first and append the plugin view. |
| `Around` | Put the default view in the placeholder supplied by the plugin. |
| `Replace` | Use the plugin view in the slot. |

If the composed result exceeds the [presentation limits](../crates/vapor-app-core/src/presentation_limits.rs), the client keeps the default. To see a plugin wrap a view, run the example test.

```sh
cargo test -p vapor-app-core --lib bonsai_namer_and_around_slot_lens_wrap_default_slot_in_icon_tile
```

### Where plugin code runs

The app core runs a TypeScript presentation in a fresh QuickJS-NG runtime. The default heap limit is 64 MiB. It checks for interruption every 10,000 interpreter steps. A default evaluation gets 40,000 steps, 50 milliseconds of thread CPU time, and a one-second wall-clock limit. Where the thread clock is unavailable, the 50 milliseconds count elapsed time.

These limits apply to each evaluation. Work between interruption checks can run past the time limit, and a single call can evaluate multiple plugins. The [optional WebAssembly interpreter](../crates/vapor-app-core/src/wasm_compute.rs) accepts bounded integer computation without imports.

The daemon runs presentations in a separate `vapor-plugin-host` process. A native helper has different permissions. Review [the package, requested permissions, and helper settings](extensions.md) before installing either kind.

## What crosses a device boundary

Opening a session on a connected host and reading a synced copy can show different titles. A host started with `--relay-content` lets Cloud Relay carry the full session during a live request. Without it, a live connection carries IDs, status, and usage. A [paired client's local replica](../crates/vapor-app-core/src/mobile_replica.rs) can also contain a copy of a row received through sync.

| Example | In the outgoing session row |
| --- | --- |
| A title you pinned locally | The title becomes `Session on another computer`. The host removes the pin. |
| A prompt about a file in the working directory | The prompt, directory, project, headline, terminal names, and attention message are blank. |
| A pull request landing | The phase, number, counts, and merge flags can travel. The repository, URL, and free-text detail are empty. |
| A custom badge | An unrecognized facet namespace can travel with an empty object. The plugin may need to rebuild the badge locally. |

The [host's filters](../crates/vapor-store/src/scrub.rs) preserve the shape older clients expect. The row can carry identifiers, timestamps, routing and settings information, and selected session art. Review the [relay's data handling](https://vapor.town/docs/cloud-relay) before assuming that a field absent from the row is absent from all traffic or storage.

### How to debug a delayed update

1. **Check the host first.** Compare `vapor sessions` on the host with the live client. A cached list can outlast the connection.
2. **Check the field.** A missing pinned title on a synced device follows the filtering rule above. Repeating sync will give the same result.
3. **Check how the change traveled.** The [outbox](../crates/vapor-store/src/sync_blobs.rs) can replace an individual JSON value above 8 KiB with a SHA-256 reference to a separate upload. The row and uploaded bytes have separate lifetimes.
4. **Check the clocks.** When the relay advertises clock bounds and supplies its time, the [receiver](../crates/vapor-store/src/sync_clock.rs) can hold a change dated too far in the future while other updates continue. A higher sync position alone does not mean every earlier row was applied.

## Earlier design work

The [original design](https://github.com/vaportown/vapor/blob/f8a262e54515cca2b5785d173fd4b5e4cad08fd8/docs/unified-architecture.md) includes candidate local models, rendering targets, and estimates for D1 and R2 storage costs. Treat those as planning assumptions. The design builds on proposals for [page plugins](https://github.com/vaportown/vapor-forum/blob/main/wiki/03-app-ui-plugin-architecture.md), [storage and sync](https://github.com/vaportown/vapor-forum/blob/main/wiki/04-sqlite-d1-sync-embeddings-and-gc.md), and [data migrations](https://github.com/vaportown/vapor-forum/blob/main/wiki/05-agentic-sdk-and-data-model.md).
