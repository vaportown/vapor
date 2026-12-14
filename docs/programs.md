# Test a Mission program in the JavaScript engine

A build session exits with code 2. What should a Mission tell you? Run the notification example from the repository root to see what the `vapor-program` library returns.

```sh
cargo test -p vapor-program --test engine -- the_documented t02_notify_on_a_session_end
```

The [engine test](../crates/vapor-program/tests/engine/) feeds three entries to the same [JavaScript function](../crates/vapor-program/tests/programs/tasks/t02_notify_on_end.js). It checks the requests below without sending a notification.

| Entry | Subject | Exit code | Text requested by `notify@1` |
| --- | --- | ---: | --- |
| `session.started@1` | `session/a` | | No effect |
| `session.ended@2` | `session/a` | 0 | `Session session/a finished.` |
| `session.ended@3` | `session/b` | 2 | `Session session/b failed with exit code 2.` |

The engine evaluates a function in isolation. It has no connection to your sessions. [Missions you run with the CLI](missions.md) use a different execution path. No command, daemon route, or app loads this library. The [repository check](../scripts/verify-repo.sh) rejects any dependency on it. A host would need a separate, confined worker to run programs from users. [Compiling a program can end the process](#compiling).

## What a program is

The caller passes three arguments to `step(state, entry, context)`. A step receives the state that the previous step returned, a single mailbox entry, and the context for that entry. Both examples below start with an empty object. The tests feed them the same three entries.

### Report the exit status

For a build failure, the message needs the session and exit code. Both come from the entry, so the function can return the state unchanged.

```js
function step(state, entry) {
  if (entry.kind !== "session.ended") return { state, effects: [] };
  const code = entry.body.exit_code;
  const text = code === 0
    ? `Session ${entry.subject} finished.`
    : `Session ${entry.subject} failed with exit code ${code}.`;
  return {
    state,
    effects: [{ command: "notify@1", args: { text }, once: `ended:${entry.key}` }],
  };
}
```

Run the final entry twice and both results carry `ended:session.ended@3`. That key gives a caller a way to recognize the same request on replay. Deciding whether to send it belongs to the caller. See [how the Mission actor handles effects](mission-actor.md#the-journal-protocol).

### Count completed sessions

To report how many sessions ended, pass the count from one call to the next in `state`. A session start leaves that count alone. Both a successful exit and a failed exit add one.

```js
function step(state, entry, context) {
  if (entry.kind !== "session.ended") return { state, effects: [] };
  const ended = (state.ended || 0) + 1;
  return {
    state: { ...state, ended },
    effects: [{ command: "notify@1", args: { text: `Sessions ended so far: ${ended}.` } }],
    note: "counted a session end",
  };
}
```

After `session/a` exits, the function returns `{"ended": 1}` as its state. When `session/b` exits, the caller supplies that state and the function requests `Sessions ended so far: 2.` Passing an empty object on both calls would produce two messages with a count of one.

<!-- watch[program.batch] -->
## Collect results in input order

<!-- claim[program.batch] -->
Give the batch example in `t08_fan_out_in.js` the keys `z`, `constructor`, and `a`. It requests a session for each key. The test supplies the results in all six possible orders without starting a session.

<!-- watch[program.batch] -->
```sh
cargo test -p vapor-program --test engine t08_
```

<!-- watch[program.batch] -->
When `a` finishes first, the example waits for the other two keys. Only a result for this round can fill a slot. The first value wins. Every order produces one notification request with the text `z=1, constructor=2, a=3`.

<!-- watch[program.batch] -->
Use a nonempty list of distinct string keys. A new round replaces an unfinished one. If a result never arrives, the example waits until the next round. A live implementation needs a batch limit and a policy for missing results.

## Function signatures

The [engine interface](../crates/vapor-program/src/lib.rs) accepts up to 64 KiB of source and a JSON array of arguments up to 384 KiB. Declare the functions at the top level.

| Function | Permitted result |
| --- | --- |
| `step(state, entry, context)` | An object with `state` (an object), `effects` (an array of objects), and an optional string `note`. No other keys. |
| A named check for a rule | `"allow"`, `"defer"`, or `"deny"` |
| `migrate(state, from, to)` | The new state object |

### What survives the JSON boundary

A result can contain strings, finite numbers, booleans, `null`, objects, and arrays. Keep it within 256 KiB and 64 levels of nesting. If a step returns a `Map` in `state`, the engine reports an invalid result and identifies the offending field. Convert the entries to data before returning them.

- Use objects with `Object.prototype` or a null prototype. Make every own property enumerable, with a string key and a data value. The serializer never calls getters or `toJSON`.
- Use dense arrays with `Array.prototype` and no extra named properties. Avoid cycles, symbol keys, and lone surrogates in strings or keys.
- The engine rejects `undefined`, functions, symbols, `BigInt`, `NaN`, and infinities. It also rejects ordinary instances of `Map`, `Set`, `RegExp`, `Error`, `Promise`, boxed primitives, and user classes.

Changing a collection’s prototype can lose data. If you give a `Map` the prototype `Object.prototype` or `null`, the serializer sees only its own enumerable data properties, often `{}`. The entries live elsewhere. A property containing another ordinary `Map` fails the same validation.

## What a program cannot do

Each run starts with a fresh QuickJS context. A program has no host functions, modules, file access, or network access. Give it the facts it needs in the arguments.

| Need | How to write the step |
| --- | --- |
| Time | Read `first_at` and `last_at` from an entry or handle a timer entry. There is no `Date`, `performance`, timer function, or `queueMicrotask`. |
| A repeatable choice | Use a value in the input. The prelude removes `Math.random`, weak references, finalizers, `WeakMap`, and `WeakSet`. |
| A function | Declare it in the source. The prelude removes `eval` and function constructors, including generator and async constructors. |
| An answer from another service | Return an effect for a caller. Promise jobs never run. An `async` step returns an invalid result, and dynamic `import()` never settles. |
| Sorting or formatting | Define the order and format in the program. `localeCompare` and the `toLocale` methods throw and suggest replacements. |
| Whole numbers | Use numbers within the precision you need. The prelude removes the `BigInt` constructor, its conversion methods, and its typed arrays. QuickJS can parse a literal such as `1n`. [The meter cannot bound its arithmetic](#what-the-engine-does-not-bound). |

The engine excludes `Proxy` and closes the stack trace hooks, including `Error.prepareStackTrace`. The [allowlist test](../crates/vapor-program/tests/programs/allowlist_walk.js) walks the objects reachable through globals and syntax. An engine upgrade that exposes a new object changes that snapshot and fails the test.

## Outcomes

Each step runs twice in separate runtimes. Both runs must agree on the kind, output, and error. A CPU interruption in either run takes precedence over the comparison. The caller gets output only on `ok`. An error has the form `<kind> at line L, column C: <message>. <hint>`.

| Kind | Where to look |
| --- | --- |
| `ok` | Both runs returned the same valid result. The caller can read the state and requested effects from a successful step. |
| `program_input` | Check the caller. Does it pass a JSON array of at most 384 KiB and a valid global function name? |
| `syntax` | Check the source size against 64 KiB, then read the parse error. |
| `exception` | Inspect the message, source location, and program stack. Uncaught length errors appear here too. |
| `invalid_output` | Inspect the named property, the result shape, and the 256 KiB limit. |
| `step_limit` or `memory_limit` | The program exhausted its step or allocation budget. Code that runs as the engine unwinds cannot restore the result. |
| `stack_limit` | Treat it as an exception. This is an uncaught `RangeError` with the overflow message. A program can throw that message itself. |
| `backstop` | At least one run reached the CPU backstop. Slow work between polls and host load can both produce this outcome. |
| `nondeterministic` | The two completed runs disagreed. Investigate the engine or the list of operations the prelude allows. |

## How limits are counted

Use [`Limits::PRODUCTION`](../crates/vapor-program/src/lib.rs) to reproduce the library defaults. A poll is a chance for QuickJS to check for interruption. A step of the QuickJS counter is much smaller than a Mission step.

| Resource | Per run | What the engine measures |
| --- | ---: | --- |
| Operations | 200 polls | QuickJS polls after about 10,000 counter steps. Backward jumps, calls, and some array operations advance the counter. Regular expressions have their own counter. |
| Heap | 32 MiB | Bytes QuickJS requests. Compilation counts toward the limit. If it leaves too many bytes allocated, the run ends with `memory_limit` before the function starts. |
| Compile ceiling | 64 MiB | Requested bytes during compilation. Crossing this limit aborts the process. |
| Stack | 256 KiB | C stack use measured from the same native depth on each run. |
| CPU time | 500 ms | Thread CPU time at a poll. Work between polls can take much longer. |

Loading the prelude, describing an error, and writing the result use a separate budget of 1,000 polls. The host uses its own code to read data properties without invoking functions in the program.

### Operand-length charges

Consider `"abcd".repeat(1000)`. QuickJS can copy all 4,000 UTF-16 units inside one native call. The [prelude](../crates/vapor-program/src/prelude.js) charges one counter step per four units, so that copy costs 1,000 steps in addition to the call.

For each wrapped operation, divide the work by the rate in the table and round down. A rate of 0.125 means eight steps per unit. The wrapper counts down in bytecode, so the charged steps contribute to `polls`. `Run::charged` reports them separately. A charge that exhausts the meter ends the run at the call site with `step_limit` and no output. When the wrapper can predict the charge, the operation never starts if the meter runs out first.

| Work | Rate (units per step) | Built-ins |
| --- | --- | --- |
| Copying or appending a UTF-16 unit | 4 | `repeat`, `padStart`, `padEnd`, string `concat`, `slice`, `substring`, `substr`, the HTML methods (`anchor` and the rest), `replace` and `replaceAll` results, `[Symbol.replace]` results, a replacement string at each match (its length, and each `$` pattern's text), `parseInt`, `parseFloat`, `Symbol.for`, and the `toString` of functions, errors, symbols, and regular expressions, plus the `source` getter |
| One character comparison of a substring search | 16 | `indexOf`, `lastIndexOf`, `includes`, `startsWith`, `endsWith`, and the scans of `split`, `replace`, `replaceAll` (positions scanned × needle length). Also covers the search for `$` in a replacement, array `indexOf`, `includes`, and `lastIndexOf` with a string (items × its length), and each default sort comparison (length of the shorter string form). |
| Converting a UTF-16 unit | 1 | `trim`, `trimStart`, `trimEnd`, `toLowerCase`, `toUpperCase`, `toWellFormed`, `isWellFormed`, the URI functions, `String.raw`, `RegExp.escape` |
| Normalizing a UTF-16 unit | 0.25 | `normalize` |
| Compiling a pattern character | 0.5 | `RegExp`, `compile`, the patterns `match`, `matchAll`, and `search` compile from a string, and the copy `split` and `matchAll` make of a regular expression |
| Parsing a JSON character | 1 | `JSON.parse`, `JSON.rawJSON` |
| Writing a JSON character | 0.125 | `JSON.stringify` charges for the result. Use a function replacer to filter properties. |
| Reading, writing, or moving an array item | 0.125 | `join`, `fill`, `sort`, `toSorted`, array `slice`, `splice`, `toSpliced`, `reverse`, `toReversed`, `copyWithin` (two units an item), `with`, `shift`, `unshift`, `Array.from` over an array, a string, or an array-like, the copy `union`, `difference`, and `symmetricDifference` make of a set |
| Reading and comparing an array item | 0.25 | array `indexOf`, `includes`, `lastIndexOf` |
| A piece of `split`, a match of `replaceAll` | 0.125 | `split`, `replaceAll` |
| Copying an argument | 0.5 | `apply`, `Reflect.apply`, `Reflect.construct` (at most 65,536, past which the engine refuses the call before reading any), `String.fromCharCode`, `String.fromCodePoint`, `Array.of`, and every call of a function `bind` made (bound and passed arguments) |
| Listing, copying, or changing an own property | 0.03125 | `Object.keys`, `values`, `entries`, `getOwnPropertyNames`, `getOwnPropertySymbols`, `getOwnPropertyDescriptors`, `assign`, `defineProperties`, `create`, `freeze`, `seal`, `isFrozen`, `isSealed`, `Reflect.ownKeys`. An array counts its length. |

### When the charge happens

- **Before a call.** A large substring search pays for the worst case. A search with at most 160,000 possible character comparisons can pay for the actual scan afterward. That threshold represents roughly one poll interval.
- **After the result.** The result determines the charge for `slice`, `substring`, `substr`, `replace`, `replaceAll`, `JSON.stringify`, `String.raw`, the `toString` methods, the `source` getter, and key lists. The native work can finish before the meter sees it.
- **During the call.** The prelude implements array `concat`, `flat`, `flatMap`, and the functions created by `bind` in bytecode. Replacement strings run through a function that applies the `$` substitutions at each match. Default `sort` and `toSorted` compare string forms with a metered function.

The wrapper converts the receiver and arguments to primitives once, in order. That keeps a second `toString`, `valueOf`, or `Symbol.toPrimitive` call from changing the amount of work after the charge. The unwrapped functions stay inside the prelude. The allowlist and [meter tests](../crates/vapor-program/tests/engine/meter.rs) check the routes back to them, including prototypes, constructors, symbol hooks, bound functions, `Reflect`, and reentrant calls.

Watch for these differences from ordinary JavaScript.

| Code path | Result in the engine |
| --- | --- |
| `JSON.stringify` with an array of property names | `TypeError`. Use a function replacer to filter the keys. Native duplicate removal and repeated property lookup can run between polls. |
| A getter for a length or protocol property that a built-in would read twice | The wrapper inspects descriptors and throws a `TypeError` naming the property. Examples include `Symbol.match`, `Symbol.isConcatSpreadable`, and `Symbol.iterator` in `Array.from`. An object-valued length also fails. |
| An array argument whose length changes during conversion | The wrapper reads its length after converting the other arguments. |
| A custom `exec` returning a match with more than 65,533 captures during string substitution | `RangeError`. The substitution function would take more arguments than a call permits. |

### How the rates were chosen

The original calibration used an optimized Apple M5 Max build. A bytecode step took about 30 ns. Sparse arrays and array-like objects took up to 300 ns per item, compared with 2 to 60 ns for dense arrays. Each rate uses the slower path and rounds to a power of two in the direction that charges more. The rates belong to the language version and stay fixed across machines.

About two million counter steps fit in the default budget. At the rates above, eight million copied units, 32 million search comparisons, two million converted units or parsed JSON characters, 250,000 written JSON characters or moved items, or one million pattern characters would each use that budget alone. The program and wrapper also consume steps.

The [timing tests](../crates/vapor-program/tests/engine/stretch.rs) compare the cost per charged step with a loop on the same machine. The limit is four times the loop cost. In the calibration runs, applying a replacement string at many matches cost 1.8 to 2.7 times as much per step.

### What the engine does not bound

**The 500 ms CPU check cannot stop a native operation in progress.** A bytecode loop can run about 10,000 iterations before a poll. One iteration can do many operations the wrappers never see. QuickJS can represent a long string by sharing shorter pieces, so a small heap can hold strings close to its 2³⁰-unit cap.

The table gives reference estimates for **one poll interval** on the calibration machine. Each iteration performs the operation once. The timing test measures shorter runs and scales them to a poll interval. A shared runner can take several times as long.

| Uncharged work | At 4 Mi UTF-16 units | At 256 Mi UTF-16 units |
| --- | ---: | ---: |
| Comparing two strings with `===`, `<`, or `switch` | About 1 second | 30 to 70 seconds |
| Hashing a string for `Map` or `Set` | About 4.5 seconds | 4 to 5 minutes |
| Looking up a different property key each time with `in` or `o[s]` | About 3.6 seconds | May hit the heap limit first |
| Converting a string with `+s`, `Number`, or `isNaN` | About 11 seconds | May hit the heap limit first |

The last two operations join the pieces of a string first. Reusing the last property key can cost much less. The timing test checks how each measured operation scales with its operand and flags a time beyond 25 times its reference. To repeat the measurements from the repository root, run this test on its own.

```sh
cargo test -p vapor-program --test engine stretch::each_uncounted_operation_grows_no_faster_than_its_operand -- --ignored --nocapture
```

Other gaps matter when designing a worker.

- A loop body of about 3,600 additions fits in 64 KiB of source and took about 0.4 seconds per poll interval in the calibration. Array spread and destructuring, long prototype lookups, `instanceof`, and garbage collection can all run between polls. A spread into a call can supply up to 65,535 arguments.
- A charge based on a result comes after the work. Writing the largest JSON result the default heap allowed took about 0.2 seconds in the calibration.
- QuickJS parses `BigInt` literals even without the constructor. An estimate for a 415,000-bit value puts squaring at about 0.12 seconds per operation, or about 20 minutes per poll interval. Decimal conversion could take about 53 minutes per interval. The timing suite excludes this arithmetic. A host accepting source would need to reject the literals before saving it.

QuickJS fixes its poll interval and string cap at compile time. A worker would need external CPU and elapsed-time limits and a way to record and retry an interrupted step. Catching an allocation failure or running an iterator’s `return` may execute code during unwinding. A limit keeps firing at subsequent polls and the engine discards the output. Each unwind point can run up to another poll interval, including any uncharged work.

Stack overflow and length caps raise errors the program can catch. An uncaught length error is an `exception`. Treat a `stack_limit` like any other exception because the program can reproduce the message.

### Compiling

The compiler counts allocations without refusing them individually. Refusing a compiler allocation can leave QuickJS in an unsafe state. A short source file can expand into hundreds of megabytes of compiled regular expressions, particularly with Unicode property classes. An allocation past the compile ceiling writes a diagnostic to standard error and aborts the process. The [ceiling test](../crates/vapor-program/tests/engine/ceiling.rs) runs in a child for that reason.

A worker would have to report that exit as a crash and disable core dumps to keep program data off disk. Its memory limit must allow at least `2 × (compile ceiling + bytes retained by earlier runtimes)`. With a 64 MiB ceiling and 8 MiB retained, [`worker_memory_floor`](../crates/vapor-program/src/lib.rs) returns 144 MiB. The factor covers the gap between requested bytes and observed memory use, which ranged from 1.15 to 1.6 times the requests.

[Compilation fixtures](../crates/vapor-program/tests/engine/corpus.rs) repeat a single shape up to the 64 KiB source limit. These measured peaks fit the 32 MiB heap. Some exceed the minimum configurable heap of 8 MiB and produce `memory_limit` before the function runs.

| Source shape | Reference compile peak |
| --- | ---: |
| Short case-insensitive Unicode character-class regular expressions | 14.5 MB |
| Curried arrow functions, sixteen deep | 14.1 MB |
| Nested arrow functions | 8.31 MB |
| Classes with fields | 6.71 MB |
| Classes with methods | 5.9 MB |
| Functions, literals, blocks, or ordinary regular expressions | 2 MB or less |

## Replay across builds

Record two identifiers with a result. The **language ID** covers the script contract, prelude, operand charges, JSON boundary, and engine version. `accepts_language` accepts `js2/quickjs-ng-0.18.0`. It rejects `js1/quickjs-ng-0.18.0`, which lacked the charges. The [language tests](../crates/vapor-program/src/tests.rs) pin the prelude to the ID. A host would have to check it when saving, loading, and replaying a program.

The **build ID** records the target, Rust optimization level and debug assertions, and a hash of the C compiler and flags obtained through `cc`. The repository check rejects profile overrides for the binding crate. The ID also fingerprints recursion depth for seven paths. These cover direct calls, array callbacks, getters, constructors, string coercion, JSON parsing, and regular expression compilation.

Compare poll counts, memory peaks, and stack depth within one build. If build IDs differ, rerun the step. Equal IDs cover the sampled paths only. The first thread to request the ID runs the probe once per process under the default engine stack limit. Give that thread more than 256 KiB of stack. The probe’s runtime stays outside the engine’s retained-runtime count.
