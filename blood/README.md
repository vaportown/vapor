# Check the shared rules

Use [Blood 0.0.30](https://github.com/anomalyco/blood/releases/tag/v0.0.30) to build the same rules as the release packages. On Apple Silicon, install Apple Clang 17 or later or upstream Clang 18 or later. Linux ARM64 needs Clang 18 or later. Run these commands from the repository root. Fetching the pinned dependencies needs a network connection. The builds and checks that follow can run offline.

```sh
(cd blood && blood pkg fetch)
(cd blood && blood --frozen test surfaces --engine native)
python3 -IB scripts/check-blood.py
cargo test --locked -p vapor-core --features blood --lib
cargo test --locked -p vapor-home --features desktop --lib
python3 -IB scripts/test-desktop-pipes.py "$(python3 -IB scripts/desktop-fixture.py --desktop)"
cargo test --locked -p vapord --features vapor-core/blood --lib home::disk::
cargo test --locked -p vapor-notify --features blood --lib
cargo test --locked -p vapor-events --features blood --lib
cargo test --locked -p vapor-store --features blood --lib -- notifications::tests field:: events::
cargo build --locked -p vapor-store --example field_trace -p vapor-field --bin vapor-field
python3 -IB scripts/field-lab/check_blood.py
cargo build --locked -p vapor-store --example field_trace -p vapor-field --bin vapor-field --features vapor-store/blood
python3 -IB scripts/field-lab/check_blood.py
cargo test --locked -p vapord --features vapor-notify/blood --test daemon_api notifications::
```

The default Rust build needs no Blood compiler. The `blood` feature links one static library with a private runtime prefix. The build checks the generated C declarations against [the Rust adapter](../crates/vapor-core/src/blood.rs). Release builders check the compiler archive against the digest in [setup-blood.sh](../scripts/setup-blood.sh).

[The headless tests](surfaces/surface_tests.blood) draw two synthetic sessions with Blood UI and TUI. They send pointer events through both renderers, switch hosts, and replay a late click. They check the same controls and filters that Home calls. The test package alone needs the terminal and window libraries. Check the native text controls and clipboard separately with [the desktop tests](../AGENTS.md#replay-the-native-desktop-journey).

On an Apple silicon Mac with Xcode, run `python3 -IB scripts/test-blood-apple.py` after fetching the locked packages. The script links the same C caller with the macOS, iPhone and iOS simulator libraries. It compares each function with the package exports and checks that all three headers declare the same types. It runs the caller on the Mac.

The iOS libraries target 17.4. The companion also supports 17.0 and currently uses Swift layout values generated from the compiled policy. The link check tests the libraries. The iOS app has its own build, device interaction tests and release.

## Who owns each decision

[Setup](policy/setup.blood) chooses Home’s next step from facts about the computer and the choices made in this run. The terminal and window share the same list, disclosures and unsaved changes. Home keeps the names, opens external tools and submits settings. Only a window that can show the review and report the result can take over the first list. A changed list needs a new review.

Home records when a target actually appeared. Blood decides whether it has remained in place for 400 ms. A missing timestamp or a failed call leaves the control unavailable.

The daemon measures free space, identifies the watch, drops a streak on a gap, and persists an incident. Blood determines whether to open the warning, recover, or keep the current state. If that call fails, Rust evaluates the same samples. The host measures and writes once.

[Terminal menus, consent and rollout](policy/limits.blood) take small sets of categories. For a paid usage menu, Rust decodes the terminal rows. Blood joins wrapped choices only when a marker or hint identifies a menu. The host validates the returned ranges. A list of prices in an ordinary reply cannot authorize a key press.

The reporting check uses five facts about the local preference, notice and overrides. The update check uses version comparisons, block flags, the rollout percentage and a bucket. No install ID crosses this boundary. Rust still reads local settings, checks release metadata and performs downloads. If a call fails, reporting and downloads stay off. A critical update still respects a block.

[Session navigation](policy/session_path.blood) chooses between a final answer, a live reader, continuing interrupted work, and reopening a conversation. Home verifies that a closed search result still matches the review. Blood sees only state flags. A native window can request a review by link index. Only Home can send the numbered request to Rex.

[Browser handoff](policy/browser.blood) accepts one opening request per review. Only its matching response can mark it opened or failed. Both the terminal and the native reader send the request number to Blood. The Markdown parser and Home keep the destination, and only a confirmed request can reach the operating system.

[Pending replies](policy/reply_watch.blood) share one clock and cancellation rule across the terminal, Mac and Linux windows. A missing queue read keeps withdrawal available for up to 75 seconds. Once the session claims the message, confirmation gets a separate deadline. Blood only sees state, timing, event and elapsed time. Home keeps the input key, rejects old receipts and waits for a final outcome before unlocking the text.

[Back and Forward](policy/visits.blood) choose the nearest available stop in each direction using two 16-bit masks. Home resolves each stop against the visible session list, request version or current mission roster. AppKit and GTK receive opaque visit numbers so they can restore the visible line after a resize. The stacks live in memory for the current Home connection and contain no drafts, reviews or executable actions.

The terminal and both desktop windows share one Home. A status filter keeps the existing search order and counts all matches before it hides any rows. If the highlighted row disappears, the terminal prefers the first session after typing and keeps the old position after a background update. The window clears a hidden selection so it cannot receive a reply. Blood chooses the available pages and actions, sets type sizes, prepares the reader, and applies text replacements at grapheme boundaries. Each frame includes three layouts for browsing sessions, reading, and hiding the sidebar. Hosts switch between them locally. Hiding the list keeps balances with the reader. A review takes over the reader and hides the editor. Home owns draft revisions, undo, and delivery. The window supplies native text input, selection, focus, and visible bounds. A control becomes available only for the view that displayed it. Scrolling past a gap leaves the skipped part unread.

[Permission menus](policy/permission.blood) take the kinds of choices offered by the client. Home checks each label, includes the full request and any future scope, and keeps the original request ID and version. Blood checks that both approval and refusal are available. No option starts selected. Changing a choice starts a fresh review. If a label is unfamiliar or the text cannot be displayed safely, the desktop leaves the request in the terminal.

The search adapter supplies normalized Unicode scalars and the original byte positions. Blood ranks the results and finds the text to highlight. The terminal, the desktop, and the daemon use the same query implementation. The Rust reference covers builds without Blood and checks the results in tests.

While you type, Home can reuse up to 4 MiB of prepared text and row data for one open search. It compares the ordered titles, chapter text, and summaries before each reuse. Edits or changes in visibility can replace the prepared rows. Larger inputs use the page reader. Clearing or closing the search drops the buffers.

[Provider activity](policy/recording.blood) separates cached tokens, new input and output before pricing. Invalid counts leave a gap. A fork cannot inherit its parent’s spend. Blood also determines when a new turn retires the previous final answer. The provider adapters read the files, match thread and response identifiers, and apply prices. Only flags and counts cross this boundary.

Blood advances the Home loop after each operation. Rust reads input, supplies clock samples, performs requests, saves drafts, and writes terminal output. Blood orders those operations, defers restarts during paste, and decides which changed cells need repainting. A terminal draw while the window is switching views earns no exposure.

A [replacement editor](policy/replacement.blood) must stay empty, live and clear of refusals for 20 ms before a switch. A Codex welcome animation requires 200 ms. New activity, a hidden prompt or an unread frame resets the timer. The PTY keeps the original client running, checks the screen and reports, tracks elapsed time and verifies the old limit again before the switch. No text or account data crosses this boundary.

The notification store asks [the lifecycle](../crates/vapor-notify/src/machine.rs) to apply a new report or a command and choose the next timer. Blood uses state flags and timestamps to decide whether a transition can go ahead. It sees no user text. Rust validates the chosen answer against the actual request. The store commits the record, its events, and any delivery together. A failed call on the write path refuses the command. Only the next-timer query can recompute a result using its two original timestamps.

[The scheduling rules](policy/schedule.blood) use one clock reading for a mission pass. A report at the poll deadline takes precedence. The host still checks the actual run, revision, and available login before committing work. For an updated usage forecast, Blood decides whether to keep the time already on screen. The new reset and claim information always wins. Builds without Blood and failed calls use the portable calculation.

[Mission watches](policy/mission_watch.blood) use a single clock sample to decide when an observation can wake a manager. A missing input breaks continuous readiness. A pending event can survive a gap or a cooldown. Rust checks the rule revision, reads the sources, retains the cursors, and records the outcome. It uses the same observation for the portable rule if the library refuses a call.

[Login recovery](policy/recovery.blood) orders the actions in the Usage menu. The input describes the state of a login, its folder and its reading. Account names and IDs stay in Home. The terminal can display the whole menu. Native links let you review a reading or open a sign-in pane. Home checks that the account is unambiguous and compares the login, reading and action again on confirmation. If the projection fails, the terminal keeps its portable menu and the native link disappears.

## What the tests establish

The [mission watch model](policy/mission_watch_tests.blood) checks the shared decision across four states and 24 transitions. It must catch both a lost pending event and a second delivery without a new event. Rust tests also compare the linked and portable rules at 6,912 combinations of inputs and time boundaries. The model takes the cooldown state as input. Rust tests cover rule replacement and late observations.

[The test runner](../scripts/check-blood.py) checks each registered test ran from the current source. It runs the pure rules in the VM and the entire suite in native, release, and guard modes. It runs 128 seeds per case and introduces one defect per temporary copy. For example, delaying a watch until one second after its cooldown must fail exactly at the deadline. Each case must fail in the altered copy, fail again on replay, and pass on the original source with the same tape. A copy without the test filesystem capability must refuse the crash test before execution.

[The event rules](policy/events.blood) decide how far a filtered read advances and which old positions leave the log. A full page stops at its final event. A short database page has searched through the head. A remote listener can then withhold host-only events. A page shortened this way keeps its original cursor, which must advance if the head is ahead. A reader already beyond the head keeps its position. Both the store and the CLI reject events inside a reported gap or outside the cursor range. A failed retention call leaves the previous cut in place. The library sees positions and limits only. Rust owns event bodies, identity, filtering and SQLite snapshots.

[The Field tests](../scripts/field-lab/check_blood.py) launch separate commands in temporary home folders. Each of 62 histories must admit a serial order that respects calls that finished before another began. Two interrupt a writer after another client sees its change and before the writer can send its reply. Blood has to account for the read without assuming the interrupted command succeeded. The tests also try 50 continuations across copies of one database and 256 combinations of replay prerequisites.

The [reservation model](policy/field_change_tests.blood) explores 207 transitions across nine states. Each file can be at revision one, at revision two, or released. The [Rust example](../crates/vapor-store/examples/field_trace.rs) compares each incremental view with a fresh SQLite read. Blood checks both revisions and each conflict against the model. Run the replay with each build. These checks cover the modeled operations and the sampled histories.

In release builds [Blood](policy/reservations.blood) checks the whole batch before Field reserves, renews or releases any file. Field passes one observation per target, including missing and expired entries. For a new reservation it passes only the current holders. The store keeps the SQLite writer lock through lookup, checks and commit. A conflict anywhere prevents every change. A malformed result stops the transaction. Rust owns the clock, identities, receipts and SQL in both builds. The source build without Blood supplies an independent comparison for every pair of observations.

The watch model checks the production decision on each transition. A three-page reader model compares the production disclosure and control checks on 81 transitions. A host that accepts an old control must fail conformance. The layout tests cover 192 combinations. A replay catches a regression that hides balances with the sidebar. The inbox model checks 45 transitions. The linked Rust tests compare the notification decisions at zero, an ordinary timestamp, and the latest representable instant. Store tests cover concurrent clients, lost replies, restart, and retention. The review histories and simulated checkpoint failures exercise proposed protocols. The daemon tests still cover actual restarts, storage failures, and delayed replies. Keep those tests when a model changes.
