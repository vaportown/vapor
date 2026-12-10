# Mission programs

> **Not in use yet.** This page describes the `vapor-program` library, the engine a Mission's program will run on. No command, daemon route, or app calls it in this release, and the process that will confine it does not exist yet. Nothing here runs a program on your machine.

A Mission program is a small JavaScript function that decides what a Mission does next. It receives the Mission's state and one entry from its mailbox, and returns the new state and a list of effects for Vapor to carry out. It computes and nothing else: the same state and entry always give the same result.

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

## What a program is

- A script, at most 64 KiB, that declares `step(state, entry, context)` at the top level. It may also declare check functions that return `"allow"`, `"defer"`, or `"deny"`, and `migrate(state, from, to)`.
- Its arguments arrive as JSON, and its result leaves as JSON: `{state, effects, note}`, with `state` an object and `effects` an array of objects.
- The result is written exactly as it is or refused, never rewritten. It may hold plain objects (prototype `Object.prototype` or `null`), arrays (prototype `Array.prototype`), strings, finite numbers, booleans, and `null`, nested at most 64 levels, with no cycles. Refused, with a message naming the key: `undefined`, functions, symbols, `BigInt`, `NaN` and `Infinity`; a `Map`, `Set`, `RegExp`, `Error`, `Promise`, boxed value, or class instance; symbol-keyed, non-enumerable, or accessor (getter and setter) properties; sparse arrays and arrays with named properties; strings or keys with a lone surrogate. No getter or `toJSON` is ever called. A `Map`, `Set`, `Promise`, or similar object whose prototype the program swapped to `Object.prototype` or `null` is written as the plain object it now claims to be: its own enumerable data, usually `{}`. Its contents are never read, and each property still passes the same checks, so a nested `Map` is still refused.
- The language id `js2/quickjs-ng-0.18.0` names the contract (the script shape, the prelude the engine runs before it with its operand-length charges, and the JSON boundary) and the engine version. A test pins the prelude to it, so changing the prelude needs a new id. Only that id is accepted: `js1/quickjs-ng-0.18.0`, the same engine without the charges, was replaced before any program was saved under it and is refused. Nothing calls the engine yet; the worker that will must check the id with `accepts_language` when a program is saved, when one is loaded, and when a step is replayed. The build id adds the target, the Rust optimisation level and debug-assertion setting of the engine's crate, a hash of the C compiler and flags the C build uses (asked of the same `cc` crate that builds it), and a hash of how deep seven native recursion paths get before their stack overflow is caught: a plain call, a callback through an array method, a getter, a constructor, a to-string coercion, the JSON parser, and the regular expression compiler. Poll counts, peaks, and stack depth are compared only within one build. The fingerprint samples paths; it does not prove that every path recurses equally deep in two builds with the same id. Replay across hosts compares ids, and a mismatch means "re-run the step; do not trust the recorded one". A repository check refuses any profile override for the engine's binding crate. The id's probe runs once per process, under the production stack limit, on the first thread that asks: that thread needs more than about 256 KiB of stack whatever the engine's limits say. Its runtime is not counted in any engine's retained runtimes.

## What a program cannot do

A program has no function that reaches outside the engine. The engine starts each run from a context that holds only standard ECMAScript built-ins, then removes the rest:

| Not available | Why |
| --- | --- |
| `Date`, `performance`, timers, `queueMicrotask` | Time reaches a program only through its entries' `first_at` and `last_at`, or a timer entry it asked for |
| `Math.random` | A step must give the same result every time |
| `eval`, and every function constructor (`Function`, generator, async) | No code is compiled at run time |
| `WeakRef`, `FinalizationRegistry`, `WeakMap`, `WeakSet` | Their behavior depends on garbage collection |
| `BigInt` (the constructor, `asIntN`, `asUintN`, and the `BigInt` typed arrays) | Not part of the language: its arithmetic runs natively for minutes between two polls. The engine always builds it and always parses a literal such as `1n`, so the prelude removes the constructor and every route to it. The static check at save will refuse a `BigInt` literal when that slice lands; until then a literal is not refused, and its arithmetic is bounded only by the worker's wall-clock kill |
| `localeCompare` and the `toLocale` methods | There is no locale; they throw and name the replacement |
| `Error.prepareStackTrace` and its relatives | Closed, so no program code runs while the engine builds an error |
| Modules, `import`, files, network, host functions | None is installed |

Promise jobs never run, so an `async` step returns a promise, which is not a valid result, and `import()` returns a promise that never settles. There is no `Proxy`. A test walks every object a program can reach from its globals and its syntax and compares the list with a reviewed snapshot, so an engine upgrade that adds anything fails the build.

## How limits are counted

The limits that decide a step's outcome count the engine's own work, so a busy machine can slow a step without changing its result.

| Limit | Value | Counted as |
| --- | --- | --- |
| Operations | 200 polls | QuickJS checks for an interrupt after roughly 10,000 steps of its own counter (backward jumps, calls, and some array built-ins), whatever each step costs. Regular expressions poll on their own counter. Built-ins whose work grows with an operand's length are charged steps for it (see below) |
| Heap | 32 MiB | Bytes QuickJS requests, counted for that one run's runtime. Refused only while code runs: compiling counts without refusing, and a program whose compile leaves the count past the limit ends as `memory_limit` without running |
| Compile ceiling | 64 MiB | The same count while compiling. Past it the engine ends the whole process (see below) |
| Stack | 256 KiB | C stack, measured from the same native depth in every run |
| CPU time | 500 ms | A backstop, read at each poll; not a bound (see below) |

The host's own work in a run (loading the prelude, describing an error, and writing the result) runs the prelude's code only, never the program's, under a separate budget of 1,000 polls. It reads the program's values through their own data properties and calls none of them.

Each step runs twice, each time in a fresh runtime. The two runs must agree on kind and output. For one build, the same program and input give the same poll count and peak bytes in every run.

### Operand-length charges

QuickJS polls every 10,000 steps however long each step takes, and one call of a built-in is one step: without more, `'x'.repeat(1e8)` or a `join` over a sparse array of length 2³² − 1 runs for seconds between two polls. The prelude puts a wrapper in place of each built-in whose work grows with an operand's length and that does that work natively without polling. The wrapper works out the units of work the built-in will do on the operands it will receive, and charges the meter for them by counting a loop down in its own bytecode: one step per `rate` units, rounded down. A call whose charge passes what the meter has left ends at the step limit inside that loop, before the built-in starts, with the same outcome as any step limit: `step_limit` at the line and column of the call, no output, the same in both runs. The charge is a pure function of the operands, so it is the same on every platform and build. `Run::charged` reports the steps charged, which are part of `polls`.

| Work | Rate (units per step) | Built-ins |
| --- | --- | --- |
| Copying or appending a UTF-16 unit | 4 | `repeat`, `padStart`, `padEnd`, string `concat`, `slice`, `substring`, `substr`, the HTML methods (`anchor` and the rest), `replace` and `replaceAll` results, `[Symbol.replace]` results, a replacement string at each match (its length, and each `$` pattern's text), `parseInt`, `parseFloat`, `Symbol.for`, and the `toString` of functions, errors, symbols, and regular expressions; the `source` getter |
| One character comparison of a substring search | 16 | `indexOf`, `lastIndexOf`, `includes`, `startsWith`, `endsWith`, and the scans of `split`, `replace`, `replaceAll` (positions scanned × needle length); the scan of a replacement string for `$`; array `indexOf`, `includes`, `lastIndexOf` with a string (items × its length); each comparison of the default sort (the shorter string form's length) |
| Converting a UTF-16 unit | 1 | `trim`, `trimStart`, `trimEnd`, `toLowerCase`, `toUpperCase`, `toWellFormed`, `isWellFormed`, the URI functions, `String.raw`, `RegExp.escape` |
| Normalizing a UTF-16 unit | 0.25 | `normalize` |
| Compiling a pattern character | 0.5 | `RegExp`, `compile`, the patterns `match`, `matchAll`, and `search` compile from a string, and the copy `split` and `matchAll` make of a regular expression |
| Parsing a JSON character | 1 | `JSON.parse`, `JSON.rawJSON` |
| Writing a JSON character | 0.125 | `JSON.stringify` (its result; an array of property names as the replacer is refused) |
| Reading, writing, or moving an array item | 0.125 | `join`, `fill`, `sort`, `toSorted`, array `slice`, `splice`, `toSpliced`, `reverse`, `toReversed`, `copyWithin` (two units an item), `with`, `shift`, `unshift`, `Array.from` over an array, a string, or an array-like, the copy `union`, `difference`, and `symmetricDifference` make of a set |
| Reading and comparing an array item | 0.25 | array `indexOf`, `includes`, `lastIndexOf` |
| A piece of `split`, a match of `replaceAll` | 0.125 | `split`, `replaceAll` |
| Copying an argument | 0.5 | `apply`, `Reflect.apply`, `Reflect.construct` (at most 65,536, past which the engine refuses the call before reading any), `String.fromCharCode`, `String.fromCodePoint`, `Array.of`, and every call of a function `bind` made (bound and passed arguments) |
| Listing, copying, or changing an own property | 0.03125 | `Object.keys`, `values`, `entries`, `getOwnPropertyNames`, `getOwnPropertySymbols`, `getOwnPropertyDescriptors`, `assign`, `defineProperties`, `create`, `freeze`, `seal`, `isFrozen`, `isSealed`, `Reflect.ownKeys`; an array counts its length |

One step of bytecode costs about 30 ns. Each rate is the measured cost of a unit of that work on the slowest path of the built-ins it covers (a sparse array or an array-like object costs up to 300 ns an item where a dense array costs 2 to 60), rounded to a power of two towards charging more, so a charged call costs about as much CPU as the bytecode its steps stand for, or less. The rates were measured on an Apple M5 Max with an optimised build; they are part of the language id, not of the machine. With the production meter of about 2,000,000 steps, the most one call can do is about 8 million copied units, 32 million search comparisons, 2 million converted units or JSON characters parsed, 250,000 JSON characters written, 250,000 array items moved, or 1 million pattern characters, each about a whole step's worth of CPU. A long-run test checks that every charged built-in with the costliest units (long strings compared by array search and the sort, a replacement string at many matches, sparse arrays, array-like objects, normalizing, writing JSON, listing properties) takes at most 4 times as long per step as a plain loop (the test's limit); the worst measured is 1.8 to 2.7 times, a replacement string at many matches.

Where the work is known only from the result (`slice`, `substring`, `substr`, `replace`, `replaceAll`, `JSON.stringify`, `String.raw`, the `toString` methods, the `source` getter, and the key lists), the charge follows the call. A search whose worst case is at most 160,000 comparisons, about one poll interval, is charged for the positions it actually scanned, after it returns; a longer one is charged its worst case before it starts. `concat`, `flat`, and `flatMap` run the standard's algorithm in the prelude's bytecode, and the functions `bind` makes are bytecode too, so the meter counts them as they go. Two built-ins would otherwise repeat native work once per match or comparison without a poll, so the wrapper hands them a function instead. `[Symbol.replace]` (and `replace` and `replaceAll`, which use it or the same substitution) with a replacement string is given a function that applies the string's `$` patterns as the engine does, so each match is a metered call charged for what it copies. Its results match the engine's with one deviation, reachable only through a program-defined `exec`: a match with more than 65,533 captures throws a `RangeError` (the function would take more arguments than a call allows), where the engine applies the string. `sort` and `toSorted` without a comparator are given one that compares string forms as the default does, converting each object once, so each comparison is a metered call charged for the units it compares.

`JSON.stringify` with an array of property names as the replacer is refused with a `TypeError`: the engine removes duplicate names and looks up every name on every object it writes, natively and without a poll, and doing that in bytecode would mean writing the whole of `JSON.stringify` again. A function replacer can filter keys instead, and is metered as it runs.

A wrapper converts `this` and its arguments to primitives itself, once and in the built-in's order, and hands the built-in those primitives, so a `toString`, `valueOf`, or `Symbol.toPrimitive` runs once and cannot give the built-in a longer value than the one charged. A length or a protocol property (`Symbol.match`, `Symbol.isConcatSpreadable`, `Symbol.iterator` for `Array.from`) that the built-in would read itself is read through property descriptors; if it is a getter, which the built-in would run a second time, the wrapper refuses the call with a `TypeError` naming the property. So is a length that is an object rather than a number. These are deviations from the standard, and so is reading an array argument's length after its other arguments are converted. The originals stay inside the prelude: no global, prototype, `constructor`, bound function, `Reflect` call, species constructor, symbol-keyed hook, getter run during a coercion, or re-entrant call reaches one. The allowlist test marks every wrapper by identity and fails if any original is reachable, and the charge tests try each of those routes.

### What the engine does not bound

- **CPU time between polls, outside the charged built-ins.** Work that is not charged runs natively, and QuickJS counts a loop iteration or a call as one step however much the code between them does. So the time between two polls is up to 10,000 times the cost of one loop iteration, and a loop body can repeat an uncounted operation as often as the 64 KiB source allows. The operations below are bounded **only** by the confined worker's wall-clock kill and CPU limit: not by the meter, and not by the heap, since strings reach the engine's cap of 2³⁰ units as ropes that share their halves and take little memory. The figures are one poll interval of a loop doing the operation once per iteration, measured on the machine above (an independent run measured some of the longest at under half these). They describe that machine, not a bound on any other: shared CI runners have measured up to about 4 times them. A long-run test prints them on every run and fails if an operation's cost grows faster than its operand, measured as a ratio within one run, or passes 25 times its figure.
  - Comparing or ordering two strings (`===`, `<`, `switch`): about 1 s at 4 Mi units, and 30 to 70 s at 256 Mi units; it grows with the length.
  - A string as a `Map` or `Set` key (hashing it): about 4.5 s at 4 Mi units, and 4 to 5 minutes at 256 Mi units.
  - A string as a property key (`in`, `o[s]`): about 3.6 s at 4 Mi units, with a new key each time (the engine reuses the key it made last, so repeating one key costs far less).
  - A string to a number (`+s`, `Number`, `isNaN`): about 11 s at 4 Mi units.
  - These last two join a rope into one string first, so a rope too long for the heap ends at `memory_limit` instead.
  - Plain bytecode: a loop body of about 3,600 additions, the most 64 KiB of source holds, takes about 0.4 s a poll interval.
  - `BigInt` arithmetic, until the static check refuses literals: squaring a 415,000-bit value takes about 0.12 s, so about 20 minutes a poll interval, and writing it in decimal about 53 minutes. No test measures it, since it leaves the language.
  - Also uncounted: spread and destructuring of long arrays (a spread into a call takes at most 65,535 arguments), property lookups through long prototype chains and `instanceof` across one, the work a built-in does before a charge that follows its result (about 0.2 s for the longest `JSON.stringify` the production heap allows), and garbage collection.

  QuickJS's poll interval and its string cap are fixed when the engine is compiled, the counter has no setter, and none of these operators can be wrapped, so this crate cannot bound them. A step the kill ends is the worker's to record and retry. The CPU backstop is read only at polls, so a run can pass it by any of the figures above before it fires.
- **Code after a limit.** Once a limit fires, the run's kind is fixed and its output discarded. Program code can still run until the next poll at each place the engine unwinds through, such as a `catch` after a refused allocation or an iterator's `return`, but it cannot change the outcome. The residual work at each such place is one poll interval of steps, about 10,000, and since a charge counts as steps, a charged built-in there runs only if its whole charge fits in that interval; uncharged work there is bounded only as above.
- **Stack depth across builds.** A stack overflow is an ordinary `RangeError` that a program can catch, and how deep it got before the overflow depends on the build and the target. `stack_limit` names an uncaught error with the engine's overflow message, which a program can also throw itself, so it is treated like any exception.
- **Length caps.** The engine's string length cap (and, until literals are refused, its `BigInt` size cap) raises ordinary errors a program can catch; uncaught, they read as an `exception` like the program's own.

### Compiling

The engine is not assumed memory-safe when an allocation is refused while compiling, so refusal is never armed there. Capping the source does not bound what compiling needs: regular expressions with a large compiled size, Unicode property classes above all, are compiled with the program, and a full-size source of them can need hundreds of megabytes. So compiling has a hard ceiling above the heap, 64 MiB by default. A request past it **ends the process**: the engine writes one line to stderr and aborts. A worker ended this way has crashed and is charged as a crash. The worker's operating-system memory limit must be at least twice the ceiling plus what earlier runtimes retained (`Limits::worker_memory_floor`), so the system never refuses an allocation inside the compiler before the ceiling ends the process. The factor covers the gap between requested bytes and real memory, which measured 1.15 to 1.6 times. The worker must also set its core-dump limit to zero, so a deliberate abort never writes a program's state to disk.

Ordinary programs need far less. Measured compile peaks for 64 KiB of one shape repeated:

| Shape | Compile peak |
| --- | --- |
| A short case-insensitive Unicode character-class regular expression | 14.5 MB |
| Curried arrow functions, sixteen deep | 14.1 MB |
| Nested arrow functions | 8.31 MB |
| Classes with fields | 6.71 MB |
| Classes with methods | 5.9 MB |
| Functions, literals, blocks, plain regular expressions | 2 MB or less |

Every one fits the 32 MiB heap. Under the smallest heap the limits allow (8 MiB), the largest of them end as `memory_limit` before running.

The engine is meant to run only inside a confined helper process, and no other part of Vapor may depend on it.

## Outcomes

| Kind | Meaning |
| --- | --- |
| `ok` | Both runs returned the same valid result |
| `syntax` | The source does not parse, or is larger than 64 KiB |
| `exception` | The program threw; the error carries its message, line, column, and the program's stack frames |
| `step_limit`, `memory_limit` | A deciding limit was passed. Once it fires, it keeps firing at every poll, and nothing the program does after it changes the outcome |
| `stack_limit` | An uncaught `RangeError` with the engine's stack overflow message (see above) |
| `invalid_output` | The result is not plain JSON data of the right shape, or is larger than 256 KiB |
| `program_input` | The input was too large or not a JSON array; this is the caller's limit |
| `backstop` | Either run passed the CPU backstop. Host load can cause this, and so can a program that is slow between polls, so it is never treated as a bug in the engine |
| `nondeterministic` | Both runs completed and differ. This means a bug in the engine or the allowlist |

Each error reads `<kind> at line L, column C: <message>. <hint>`, where the hint says what to change.
