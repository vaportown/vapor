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
- Its arguments arrive as JSON, and its result leaves as JSON: `{state, effects, note}`, with `state` an object and `effects` an array of objects. The result is serialized once. `undefined`, functions, symbols, `BigInt`, `NaN`, `Infinity`, cycles, and nesting deeper than 64 levels are refused rather than dropped or rewritten.
- The language id `js1/quickjs-ng-0.18.0` names both the contract and the engine build that runs it.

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

Promise jobs never run, so an `async` step returns a promise, which is not a valid result. A test walks every object a program can reach from its globals and its syntax and compares the list with a reviewed snapshot, so an engine upgrade that adds anything fails the build.

## How limits are counted

The limits that decide a step's outcome count the engine's own work, so a busy machine can slow a step without changing its result.

| Limit | Value | Counted as |
| --- | --- | --- |
| Operations | 200 polls | QuickJS checks for an interrupt after roughly 10,000 steps of its own counter (backward jumps, calls, and some array built-ins). Regular expressions poll on their own counter, and the output's serialization runs JavaScript, so both spend the meter |
| Heap | 32 MiB | Bytes QuickJS requests, counted for that one run's runtime |
| Stack | 256 KiB | C stack, measured from the same native depth in every run |
| CPU time | 500 ms | Read at each poll. A backstop only: it never decides between two completed runs |

Each step runs twice, each time in a fresh runtime. The two runs must agree on kind and output. For one engine build on one target, the same program and input give the same poll count and peak bytes in every run.

## Outcomes

| Kind | Meaning |
| --- | --- |
| `ok` | Both runs returned the same valid result |
| `syntax` | The source does not parse, or is larger than 64 KiB |
| `exception` | The program threw; the error carries its message, line, column, and the program's stack frames |
| `step_limit`, `memory_limit`, `stack_limit` | A deciding limit was passed. A limit cannot be caught: once it fires, it keeps firing |
| `invalid_output` | The result is not valid JSON of the right shape, or is larger than 256 KiB |
| `program_input` | The input was too large or not a JSON array; this is the caller's limit |
| `backstop` | Either run passed the CPU backstop. Host load can cause this, so it is never treated as a bug |
| `nondeterministic` | Both runs completed and differ. This means a bug in the engine or the allowlist |

Each error reads `<kind> at line L, column C: <message>. <hint>`, where the hint says what to change.
