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
- The language id `js1/quickjs-ng-0.18.0` names the contract (the script shape, the prelude the engine runs before it, and the JSON boundary) and the engine version. A test pins the prelude to it, so changing the prelude needs a new id. The build id adds the target, the Rust optimisation level and debug-assertion setting of the engine's crate, a hash of the C compiler and flags the C build uses (asked of the same `cc` crate that builds it), and a hash of how deep seven native recursion paths get before their stack overflow is caught: a plain call, a callback through an array method, a getter, a constructor, a to-string coercion, the JSON parser, and the regular expression compiler. Poll counts, peaks, and stack depth are compared only within one build. The fingerprint samples paths; it does not prove that every path recurses equally deep in two builds with the same id. Replay across hosts compares ids, and a mismatch means "re-run the step; do not trust the recorded one". A repository check refuses any profile override for the engine's binding crate. The id's probe runs once per process, under the production stack limit, on the first thread that asks: that thread needs more than about 256 KiB of stack whatever the engine's limits say. Its runtime is not counted in any engine's retained runtimes.

## What a program cannot do

A program has no function that reaches outside the engine. The engine starts each run from a context that holds only standard ECMAScript built-ins, then removes the rest:

| Not available | Why |
| --- | --- |
| `Date`, `performance`, timers, `queueMicrotask` | Time reaches a program only through its entries' `first_at` and `last_at`, or a timer entry it asked for |
| `Math.random` | A step must give the same result every time |
| `eval`, and every function constructor (`Function`, generator, async) | No code is compiled at run time |
| `WeakRef`, `FinalizationRegistry`, `WeakMap`, `WeakSet` | Their behavior depends on garbage collection |
| `localeCompare` and the `toLocale` methods | There is no locale; they throw and name the replacement |
| `Error.prepareStackTrace` and its relatives | Closed, so no program code runs while the engine builds an error |
| Modules, `import`, files, network, host functions | None is installed |

Promise jobs never run, so an `async` step returns a promise, which is not a valid result, and `import()` returns a promise that never settles. There is no `Proxy`. A test walks every object a program can reach from its globals and its syntax and compares the list with a reviewed snapshot, so an engine upgrade that adds anything fails the build.

## How limits are counted

The limits that decide a step's outcome count the engine's own work, so a busy machine can slow a step without changing its result.

| Limit | Value | Counted as |
| --- | --- | --- |
| Operations | 200 polls | QuickJS checks for an interrupt after roughly 10,000 steps of its own counter (backward jumps, calls, and some array built-ins), whatever each step costs. Regular expressions poll on their own counter |
| Heap | 32 MiB | Bytes QuickJS requests, counted for that one run's runtime. Refused only while code runs: compiling counts without refusing, and a program whose compile leaves the count past the limit ends as `memory_limit` without running |
| Compile ceiling | 64 MiB | The same count while compiling. Past it the engine ends the whole process (see below) |
| Stack | 256 KiB | C stack, measured from the same native depth in every run |
| CPU time | 500 ms | A backstop, read at each poll; not a bound (see below) |

The host's own work in a run (loading the prelude, describing an error, and writing the result) runs the prelude's code only, never the program's, under a separate budget of 1,000 polls. It reads the program's values through their own data properties and calls none of them.

Each step runs twice, each time in a fresh runtime. The two runs must agree on kind and output. For one build, the same program and input give the same poll count and peak bytes in every run.

### What the engine does not bound

- **CPU time.** A poll comes every 10,000 steps however long each step takes, so one call of a built-in over a large string or array can run for seconds between two polls. The backstop is read only at polls, so it can be passed by a wide margin. The process that runs the engine has to bound it from outside, with a deadline and a CPU limit; that process does not exist yet.
- **Code after a limit.** Once a limit fires, the run's kind is fixed and its output discarded. Program code can still run until the next poll at each place the engine unwinds through, such as a `catch` after a refused allocation or an iterator's `return`, but it cannot change the outcome.
- **Stack depth across builds.** A stack overflow is an ordinary `RangeError` that a program can catch, and how deep it got before the overflow depends on the build and the target. `stack_limit` names an uncaught error with the engine's overflow message, which a program can also throw itself, so it is treated like any exception.
- **Length caps.** The engine's caps on string and `BigInt` size raise ordinary errors a program can catch; uncaught, they read as an `exception` like the program's own.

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
