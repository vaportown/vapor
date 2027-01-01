# Check the shared rules

Use [Blood 0.0.29](https://github.com/anomalyco/blood/releases/tag/v0.0.29) to build the same rules as the release packages. Run these commands from the repository root. Fetching the pinned verification package needs a network connection. The builds and checks that follow can run offline.

```sh
(cd blood/policy && blood pkg fetch)
python3 -IB scripts/check-blood.py
cargo test --locked -p vapor-core --features blood --lib
cargo test --locked -p vapor-home --features desktop --lib
python3 -IB scripts/test-desktop-pipes.py "$(python3 -IB scripts/desktop-fixture.py --desktop)"
cargo test --locked -p vapord --features vapor-core/blood --lib home::disk::
```

The default Rust build needs no Blood compiler. The `blood` feature links one static library with a private runtime prefix. The build checks the generated C declarations against [the Rust adapter](../crates/vapor-core/src/blood.rs). Release builders check the compiler archive against the digest in [setup-blood.sh](../scripts/setup-blood.sh).

## Who owns each decision

Home records when a target actually appeared. Blood decides whether it has remained in place for 400 ms. A missing timestamp or a failed call leaves the control unavailable.

The daemon measures free space, identifies the watch, drops a streak on a gap, and persists an incident. Blood determines whether to open the warning, recover, or keep the current state. If that call fails, Rust evaluates the same samples. The host measures and writes once.

The terminal and both desktop windows share one Home. Blood chooses the available pages and actions, sets type sizes, prepares the reader, and applies text replacements at grapheme boundaries. Home owns draft revisions, undo, and delivery. The window supplies native text input, selection, focus, and visible bounds. A control becomes available only for the view that displayed it. Scrolling past a gap leaves the skipped part unread.

The search adapter supplies normalized Unicode scalars and the original byte positions. Blood ranks the results and finds the text to highlight. The terminal, the desktop, and the daemon use the same query implementation. The Rust reference covers builds without Blood and checks the results in tests.

## What the tests establish

[The test runner](../scripts/check-blood.py) checks each registered test ran from the current source. It runs the pure rules in the VM and the entire suite in native, release, and guard modes. It changes the timing boundary in a temporary copy, finds a failure, and replays it against both versions. A second copy removes the test filesystem capability and must refuse the crash test before execution.

The watch model checks the production decision on each transition. The review histories and simulated checkpoint failures exercise proposed protocols. The daemon tests still cover actual restarts, storage failures, and delayed replies. Keep those tests when a model changes.
