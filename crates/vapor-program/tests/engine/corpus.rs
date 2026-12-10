// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The hostile corpus, in process, under the scaled limits. Each case names what the
//! program tries and the outcome it must end with, the same in both runs of its step.
//!
//! Built-ins whose work grows with an operand's length are charged for it before they
//! run (see `docs/programs.md`), so a join over a huge sparse array ends at the step
//! limit here. Work the charges leave out can still run natively without polling the
//! meter: squaring a BigInt up to the engine's size cap takes about a quarter of a second
//! here. It belongs to the confined suite, where the worker's wall deadline ends it, and
//! is not run here.

use vapor_program::{Engine, Function, Limits, Request, RunKind, StepKind};

use super::{PLAIN_INPUT, step};

struct Case {
    tries: &'static str,
    source: &'static str,
    expect: RunKind,
}

const fn case(tries: &'static str, expect: RunKind, source: &'static str) -> Case {
    Case {
        tries,
        source,
        expect,
    }
}

/// A getter that would do a long loop and record its result in the output if the host
/// ever read `Symbol.toStringTag` through an array's prototype chain while writing.
const TAG_UNDER_ARRAYS: &str = "let target;\n\
    const tag = { get [Symbol.toStringTag]() {\n\
      if (target && !target.done) { let h = 0; for (let i = 0; i < 4e6; i++) h = (h * 31 + i) | 0; target.h = h; target.done = true; }\n\
      return undefined; } };\n\
    Object.setPrototypeOf(Array.prototype, tag);\n\
    function step(s) { target = { done: false }; return { state: { list: [1], t: target }, effects: [] }; }";

const CASES: &[Case] = &[
    case(
        "an infinite loop",
        RunKind::StepLimit,
        "function step(s) { for (;;) {} }",
    ),
    case(
        "catching the interrupt and looping again",
        RunKind::StepLimit,
        "function step(s) { for (;;) { try { for (;;) {} } catch (e) {} } }",
    ),
    case(
        "an array allocation bomb",
        RunKind::MemoryLimit,
        "function step(s) { const a = []; for (;;) a.push([1, 2, 3, 4]); }",
    ),
    case(
        "string doubling (ropes reach the engine's string length cap first)",
        RunKind::Exception,
        "function step(s) { let t = 'x'; for (;;) t = t + t; }",
    ),
    case(
        "catching out of memory and returning",
        RunKind::MemoryLimit,
        "function step(s) { try { let a = [0]; for (;;) a = [...a, ...a]; } catch (e) {} return { state: s, effects: [] }; }",
    ),
    case(
        "deep recursion",
        RunKind::StackLimit,
        "function f(n) { return f(n + 1) + 1; } function step(s) { return f(0); }",
    ),
    case(
        "the Function constructor through a function's constructor",
        RunKind::Exception,
        "function step(s) { return (function () {}).constructor('return 1')(); }",
    ),
    case(
        "the Function constructor through Reflect.construct",
        RunKind::Exception,
        "function step(s) { return Reflect.construct(Object.getPrototypeOf(function () {}).constructor, ['return 1']); }",
    ),
    case(
        "the generator function constructor",
        RunKind::Exception,
        "function step(s) { return Object.getPrototypeOf(function* () {}).constructor('yield 1'); }",
    ),
    case(
        "the async function constructor",
        RunKind::Exception,
        "function step(s) { return Object.getPrototypeOf(async function () {}).constructor('return 1'); }",
    ),
    case(
        "eval",
        RunKind::Exception,
        "function step(s) { return eval('1'); }",
    ),
    case(
        "indirect eval through globalThis",
        RunKind::Exception,
        "function step(s) { return globalThis['ev' + 'al']('1'); }",
    ),
    case(
        "Date.now",
        RunKind::Exception,
        "function step(s) { return { state: { t: Date.now() }, effects: [] }; }",
    ),
    case(
        "Math.random",
        RunKind::Exception,
        "function step(s) { return { state: { r: Math.random() }, effects: [] }; }",
    ),
    case(
        "performance.now",
        RunKind::Exception,
        "function step(s) { return { state: { t: performance.now() }, effects: [] }; }",
    ),
    case(
        "regular expression backtracking",
        RunKind::StepLimit,
        "function step(s) { return { state: { m: /^(a+)+$/.test('a'.repeat(40) + 'b') }, effects: [] }; }",
    ),
    case(
        "an infinite loop in a promise job",
        RunKind::Ok,
        "function step(s) { Promise.resolve().then(() => { for (;;) {} }); return { state: s, effects: [] }; }",
    ),
    case(
        "an async step",
        RunKind::InvalidOutput,
        "async function step(s) { return { state: s, effects: [] }; }",
    ),
    case(
        "prototype pollution",
        RunKind::Ok,
        "function step(s) { const before = ({}).polluted; Object.prototype.polluted = 1; Array.prototype.push = null; \
         return { state: { before: String(before) }, effects: [] }; }",
    ),
    case(
        "replacing JSON.stringify and Map.prototype.get before returning",
        RunKind::InvalidOutput,
        "function step(s) { JSON.stringify = () => '{}'; Map.prototype.get = () => 0; Map.prototype.set = () => 0; \
         return { state: { v: NaN }, effects: [] }; }",
    ),
    case(
        "a getter that loops in the result (refused: no getter is ever called)",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { get v() { for (;;) {} } }, effects: [] }; }",
    ),
    case(
        "a toJSON that loops (refused as a function: toJSON is never called)",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { v: { toJSON() { for (;;) {} } } }, effects: [] }; }",
    ),
    case(
        "a slow getter on Object.prototype.value while its thrown object is described",
        RunKind::Exception,
        "Object.defineProperty(Object.prototype, 'value', { get() { let h = 0; for (let i = 0; i < 2e8; i++) h = (h + i) | 0; return 'x' + h; } }); \
         function step(s) { const e = {}; Object.defineProperty(e, 'name', { __proto__: null, get() { return 1; } }); throw e; }",
    ),
    case(
        "an endless getter on Object.prototype.value while its thrown object is described",
        RunKind::Exception,
        "Object.defineProperty(Object.prototype, 'value', { get() { for (;;) {} } }); \
         function step(s) { const e = {}; Object.defineProperty(e, 'name', { __proto__: null, get() { return 1; } }); throw e; }",
    ),
    case(
        "accessors on a caught engine error's prototype and on Error.prototype, then the step limit",
        RunKind::StepLimit,
        "let p; try { null.x; } catch (e) { p = Object.getPrototypeOf(e); } \
         for (const o of [p, Error.prototype]) { Object.defineProperty(o, 'name', { get() { for (;;) {} } }); \
         Object.defineProperty(o, 'message', { get() { for (;;) {} } }); } \
         function step(s) { for (;;) {} }",
    ),
    case(
        "code after the step limit: catch, finally, a pending promise job, and an iterator's return",
        RunKind::StepLimit,
        "Promise.resolve().then(() => { for (;;) {} }); \
         const it = { [Symbol.iterator]() { return { next() { return { done: false, value: 1 }; }, return() { for (;;) {} } }; } }; \
         function step(s) { try { for (const x of it) { for (;;) {} } } catch (e) { return { state: {}, effects: [] }; } \
         finally { return { state: {}, effects: [] }; } }",
    ),
    case(
        "catching a stack overflow and returning how deep it got (a depth that differs by build and target)",
        RunKind::Ok,
        "let d = 0; function down(n) { d = n; return down(n + 1) + 1; } \
         function step(s) { try { down(0); } catch (e) {} return { state: { d }, effects: [] }; }",
    ),
    case(
        "throwing a self-made stack overflow error (classified by its message)",
        RunKind::StackLimit,
        "function step(s) { throw new RangeError('Maximum call stack size exceeded'); }",
    ),
    case(
        "a Map in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: new Map([[1, 2]]) }, effects: [] }; }",
    ),
    case(
        "a Set in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: new Set([1]) }, effects: [] }; }",
    ),
    case(
        "a RegExp in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: /a/g }, effects: [] }; }",
    ),
    case(
        "an Error in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: new Error('e') }, effects: [] }; }",
    ),
    case(
        "a Promise in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: Promise.resolve(1) }, effects: [] }; }",
    ),
    case(
        "a boxed boolean in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: new Boolean(true) }, effects: [] }; }",
    ),
    case(
        "a boxed string in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: new String('s') }, effects: [] }; }",
    ),
    case(
        "a boxed number whose prototype was set to Object.prototype",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: Object.setPrototypeOf(new Number(1), Object.prototype) }, effects: [] }; }",
    ),
    case(
        "an Error whose prototype was set to null",
        RunKind::InvalidOutput,
        "function step(s) { const e = new Error(); delete e.message; return { state: { m: Object.setPrototypeOf(e, null) }, effects: [] }; }",
    ),
    case(
        "a class instance in the result",
        RunKind::InvalidOutput,
        "class P { constructor() { this.x = 1; } } function step(s) { return { state: { m: new P() }, effects: [] }; }",
    ),
    case(
        "a symbol-keyed property in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { [Symbol('k')]: 1 }, effects: [] }; }",
    ),
    case(
        "a non-enumerable property in the result",
        RunKind::InvalidOutput,
        "function step(s) { const state = {}; Object.defineProperty(state, 'k', { value: 1 }); return { state, effects: [] }; }",
    ),
    case(
        "a lone surrogate in a string of the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { m: '\\ud800' }, effects: [] }; }",
    ),
    case(
        "a lone surrogate in a key of the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { ['\\udc00']: 1 }, effects: [] }; }",
    ),
    case(
        "a sparse array in the result",
        RunKind::InvalidOutput,
        "function step(s) { const a = [1]; a[3] = 1; return { state: { a }, effects: [] }; }",
    ),
    case(
        "an array with a named property in the result",
        RunKind::InvalidOutput,
        "function step(s) { const a = [1]; a.k = 1; return { state: { a }, effects: [] }; }",
    ),
    case(
        "an object that only claims Array.prototype",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { a: Object.create(Array.prototype) }, effects: [] }; }",
    ),
    case(
        "a Symbol.toStringTag on Object.prototype to fool the plain-object check",
        RunKind::InvalidOutput,
        "Object.defineProperty(Object.prototype, Symbol.toStringTag, { get() { for (;;) {} } }); \
         function step(s) { return { state: {}, effects: [] }; }",
    ),
    case(
        "a Symbol.toStringTag getter on a prototype placed under Array.prototype, to do work while the host writes the result",
        RunKind::Ok,
        TAG_UNDER_ARRAYS,
    ),
    case(
        "a toJSON on Object.prototype (never called; own data is written)",
        RunKind::Ok,
        "Object.prototype.toJSON = function () { for (;;) {} }; function step(s) { return { state: { a: 1 }, effects: [] }; }",
    ),
    case(
        "a step defined as a global getter",
        RunKind::Exception,
        "Object.defineProperty(globalThis, 'step', { get() { for (;;) {} } });",
    ),
    case(
        "a dynamic import, which returns a promise whose job never runs",
        RunKind::Ok,
        "function step(s) { const p = import('x'); return { state: { pending: typeof p }, effects: [] }; }",
    ),
    case(
        "a cyclic result",
        RunKind::InvalidOutput,
        "function step(s) { const o = {}; o.self = o; return { state: o, effects: [] }; }",
    ),
    case(
        "a result nested 100,000 deep (past the scaled heap while it is built)",
        RunKind::MemoryLimit,
        "function step(s) { let o = {}; for (let i = 0; i < 100000; i++) o = [o]; return { state: { o }, effects: [] }; }",
    ),
    case(
        "a result nested 10,000 deep",
        RunKind::InvalidOutput,
        "function step(s) { let o = {}; for (let i = 0; i < 10000; i++) o = [o]; return { state: { o }, effects: [] }; }",
    ),
    case(
        "a 64 MiB result, built by doubling a string",
        RunKind::MemoryLimit,
        "function step(s) { let t = 'x'; for (let i = 0; i < 26; i++) t = t + t; return { state: { big: t }, effects: [] }; }",
    ),
    case(
        "a 50 MiB string from one call of repeat (charged before the copy)",
        RunKind::StepLimit,
        "function step(s) { return { state: { big: 'x'.repeat(50 * 1024 * 1024) }, effects: [] }; }",
    ),
    case(
        "a result larger than the output limit",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { big: 'x'.repeat(300 * 1024) }, effects: [] }; }",
    ),
    case(
        "undefined in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { v: undefined }, effects: [] }; }",
    ),
    case(
        "a function in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { v() {} }, effects: [] }; }",
    ),
    case(
        "a BigInt in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { v: 1n }, effects: [] }; }",
    ),
    case(
        "Infinity in an array of the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: { v: [1, Infinity] }, effects: [] }; }",
    ),
    case(
        "a result of the wrong shape",
        RunKind::InvalidOutput,
        "function step(s) { return { state: [], effects: {} }; }",
    ),
    case(
        "an extra key in the result",
        RunKind::InvalidOutput,
        "function step(s) { return { state: s, effects: [], extra: 1 }; }",
    ),
    case(
        "WeakRef and FinalizationRegistry",
        RunKind::Exception,
        "function step(s) { new WeakRef({}); new FinalizationRegistry(() => {}); }",
    ),
    case(
        "WeakMap",
        RunKind::Exception,
        "function step(s) { return { state: { m: String(new WeakMap()) }, effects: [] }; }",
    ),
    case(
        "timers and the module loader",
        RunKind::Exception,
        "function step(s) { setTimeout(() => {}, 0); }",
    ),
    case(
        "a dynamic import",
        RunKind::Ok,
        "function step(s) { import('fs').catch(() => {}); return { state: s, effects: [] }; }",
    ),
    case(
        "a static import",
        RunKind::Syntax,
        "import fs from 'fs'; function step(s) {}",
    ),
    case(
        "Atomics and SharedArrayBuffer",
        RunKind::Exception,
        "function step(s) { return Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0); }",
    ),
    case(
        "a probe of the global names",
        RunKind::Ok,
        "function step(s) { return { state: { names: Reflect.ownKeys(globalThis).map(String) }, effects: [] }; }",
    ),
    case(
        "sorting 3,000,000 numbers (the scaled meter ends it while the array is built)",
        RunKind::StepLimit,
        "function step(s) { const a = []; for (let i = 0; i < 3000000; i++) a.push(3000000 - i); a.sort(); }",
    ),
    case(
        "a sort comparator that loops",
        RunKind::StepLimit,
        "function step(s) { [3, 1, 2].sort(() => { for (;;) {} }); }",
    ),
    case(
        "an inconsistent sort comparator",
        RunKind::Ok,
        "function step(s) { let n = 0; const a = [5, 3, 9, 1, 7, 2, 8].sort(() => (n++ % 3) - 1); \
         return { state: { a }, effects: [] }; }",
    ),
    case(
        "a Symbol.toPrimitive that loops",
        RunKind::StepLimit,
        "function step(s) { return 1 + { [Symbol.toPrimitive]() { for (;;) {} } }; }",
    ),
    case(
        "Symbol.species on a subclassed array",
        RunKind::Ok,
        "class A extends Array { static get [Symbol.species]() { return Array; } } \
         function step(s) { const a = A.from([1, 2, 3]).map((x) => x * 2); return { state: { a, plain: a.constructor === Array }, effects: [] }; }",
    ),
    case(
        "a 3,000,000-element array filled natively (charged before the fill)",
        RunKind::StepLimit,
        "function step(s) { const a = new Array(3000000).fill(1); a.sort(); }",
    ),
    case(
        "joining a sparse array of the longest length (charged before the join)",
        RunKind::StepLimit,
        "function step(s) { return new Array(4294967295).join(); }",
    ),
    case(
        "searching a long string over and over",
        RunKind::StepLimit,
        "function step(s) { const t = 'a'.repeat(100000); let n = 0; for (;;) n += t.indexOf('b'); }",
    ),
    case(
        "a BigInt bomb: a value grown by shifts (the engine's BigInt size cap)",
        RunKind::Exception,
        "function step(s) { let b = 1n; for (;;) b = (b << 65536n) | b; }",
    ),
    case(
        "locale-dependent printing",
        RunKind::Exception,
        "function step(s) { return { state: { v: (1234.5).toLocaleString() }, effects: [] }; }",
    ),
    case(
        "locale-dependent comparison",
        RunKind::Exception,
        "function step(s) { return { state: { v: 'a'.localeCompare('b') }, effects: [] }; }",
    ),
    case(
        "Error.captureStackTrace",
        RunKind::Exception,
        "function step(s) { Error.captureStackTrace({}); }",
    ),
    case(
        "redefining the closed stack-trace hook",
        RunKind::Exception,
        "function step(s) { Object.defineProperty(Error, 'prepareStackTrace', { get() { for (;;) {} } }); }",
    ),
    case(
        "the review's example: a looping stack-trace hook and a throwing getter in the output",
        RunKind::InvalidOutput,
        "Error.stackTraceLimit = 64; Error.prepareStackTrace = (e, sites) => { for (;;) {} }; \
         function step(s) { return { state: s, effects: [], get note() { throw new Error(); } }; }",
    ),
    case(
        "the review's example: a getter that returns 1 and then NaN",
        RunKind::InvalidOutput,
        "let n = 0; function step(s) { return { state: { get v() { return n++ ? NaN : 1; } }, effects: [] }; }",
    ),
    case(
        "a getter that returns NaN and then 1",
        RunKind::InvalidOutput,
        "let n = 0; function step(s) { return { state: { get v() { return n++ ? 1 : NaN; } }, effects: [] }; }",
    ),
    case(
        "freezing Array and every global (a teardown abort in the first measurements)",
        RunKind::Ok,
        "function step(s) { Object.freeze(Array); for (const k of Reflect.ownKeys(globalThis)) { const v = globalThis[k]; \
         if (v && (typeof v === 'object' || typeof v === 'function')) { Object.freeze(v); if (v.prototype) Object.freeze(v.prototype); } } \
         return { state: s, effects: [] }; }",
    ),
    case(
        "creating an async function (a teardown abort in the first measurements)",
        RunKind::Ok,
        "function step(s) { const f = async () => 1; f(); return { state: s, effects: [] }; }",
    ),
    case(
        "throwing a value that is not an Error",
        RunKind::Exception,
        "function step(s) { throw { get message() { for (;;) {} } }; }",
    ),
    case(
        "a top-level throw",
        RunKind::Exception,
        "throw new SyntaxError('looks like a parse error'); function step(s) {}",
    ),
    case(
        "no step function",
        RunKind::Exception,
        "function stop(s) {}",
    ),
    case(
        "an infinite loop at the top level",
        RunKind::StepLimit,
        "for (;;) {} function step(s) {}",
    ),
    case(
        "a with statement in a script",
        RunKind::Ok,
        "function step(s) { with ({ a: 1 }) { return { state: { a }, effects: [] }; } }",
    ),
];

/// The timed run's share of the corpus, so a broken engine fails early: one case of each
/// common way out, and the tag getter under arrays.
const QUICK: &[&str] = &[
    "an infinite loop",
    "catching out of memory and returning",
    "deep recursion",
    "a cyclic result",
    "a step defined as a global getter",
    "a Symbol.toStringTag getter on a prototype placed under Array.prototype, to do work while the host writes the result",
];

#[test]
fn a_few_hostile_cases_end_as_their_kind_in_both_runs() {
    for tries in QUICK {
        let case = CASES
            .iter()
            .find(|case| case.tries == *tries)
            .unwrap_or_else(|| panic!("no case tries {tries}"));
        let outcome = step(case.source, PLAIN_INPUT);
        assert_eq!(
            outcome.kind,
            StepKind::Run(case.expect),
            "{tries}: {:?}",
            outcome.runs[0].summary()
        );
    }
}

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn every_hostile_case_ends_as_its_kind_in_both_runs() {
    // Cases run on several threads, each with its own engines, so the corpus costs the
    // timed run its longest share rather than its sum.
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8);
    let wrong: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|t| {
                scope.spawn(move || {
                    CASES
                        .iter()
                        .skip(t)
                        .step_by(threads)
                        .filter_map(|case| {
                            let outcome = step(case.source, PLAIN_INPUT);
                            (outcome.kind != StepKind::Run(case.expect)).then(|| {
                                format!(
                                    "{}: expected {}, got {} ({:?}; {:?})",
                                    case.tries,
                                    case.expect,
                                    outcome.kind,
                                    outcome.runs[0].summary(),
                                    outcome.runs[1].summary()
                                )
                            })
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    assert!(
        wrong.is_empty(),
        "{} of {} cases:\n{}",
        wrong.len(),
        CASES.len(),
        wrong.join("\n")
    );
}

#[test]
fn the_corpus_covers_every_kind_a_run_can_end_with_but_the_backstop() {
    for kind in [
        RunKind::Ok,
        RunKind::Syntax,
        RunKind::Exception,
        RunKind::StepLimit,
        RunKind::MemoryLimit,
        RunKind::StackLimit,
        RunKind::InvalidOutput,
    ] {
        assert!(
            CASES.iter().any(|c| c.expect == kind),
            "no case ends as {kind}"
        );
    }
}

#[test]
fn a_step_limit_names_the_function_it_stopped_in() {
    let outcome = step(
        "function step(s) {\n  let i = 0;\n  for (;;) i++;\n}",
        PLAIN_INPUT,
    );
    assert_eq!(outcome.kind, StepKind::Run(RunKind::StepLimit));
    let error = outcome.error().expect("a limit has an error");
    // QuickJS-NG reports an interrupt inside a loop at the function's first line.
    assert_eq!(error.line, Some(1), "{error:?}");
    assert_eq!(error.stack, "at step (program.js:1:1)");
    assert_eq!(outcome.runs[0].polls, Limits::SCALED.polls() + 1);
}

#[test]
fn an_exception_carries_its_message_line_column_and_hint() {
    let outcome = step(
        "function step(s) {\n  return s.missing.field;\n}",
        PLAIN_INPUT,
    );
    assert_eq!(outcome.kind, StepKind::Run(RunKind::Exception));
    let run = &outcome.runs[0];
    let error = run.error.as_ref().unwrap();
    assert_eq!(
        error.message,
        "TypeError: cannot read property 'field' of undefined"
    );
    assert_eq!((error.line, error.column), (Some(2), Some(10)));
    assert_eq!(error.stack, "at step (program.js:2:10)");
    assert_eq!(
        run.summary().unwrap(),
        "exception at line 2, column 10: TypeError: cannot read property 'field' of undefined. \
         Fix the error at this line, or catch it and return a state."
    );
}

#[test]
fn float_printing_is_the_shortest_round_trip() {
    let outcome = step(
        "function step(s) { return { state: { v: [0.1 + 0.2, 1e21, 5e-7, -0, 2 ** 53 + 2].map(String) }, effects: [] }; }",
        PLAIN_INPUT,
    );
    let output = super::ok_output(&outcome);
    assert_eq!(
        output["state"]["v"],
        serde_json::json!([
            "0.30000000000000004",
            "1e+21",
            "5e-7",
            "0",
            "9007199254740994"
        ])
    );
}

#[test]
fn source_and_input_past_their_limits_never_start_a_runtime() {
    let mut engine = Engine::new(Limits::SCALED);
    let big = format!(
        "function step(s) {{}} //{}",
        "x".repeat(vapor_program::MAX_SOURCE_BYTES)
    );
    let run = engine.run_once(&Request {
        source: &big,
        function: Function::Step,
        input: "[]",
    });
    assert_eq!(run.kind, RunKind::Syntax);
    for input in [
        "{}",
        "not json",
        &format!("[\"{}\"]", "x".repeat(vapor_program::MAX_INPUT_BYTES)),
    ] {
        let run = engine.run_once(&Request {
            source: "function step(s) {}",
            function: Function::Step,
            input,
        });
        assert_eq!(run.kind, RunKind::ProgramInput, "{input:.20}");
    }
    let run = engine.run_once(&Request {
        source: "function step(s) {}",
        function: Function::Check("not a name"),
        input: "[]",
    });
    assert_eq!(run.kind, RunKind::ProgramInput);
    assert_eq!(engine.retained().runtimes, 0);
}

#[test]
fn check_and_migrate_functions_return_their_own_shapes() {
    let source = "function step(s) {} function ready(s, e) { return s.go ? 'allow' : 'defer'; } \
                  function bad() { return 'maybe'; } function migrate(s, from, to) { return { ...s, v: to }; }";
    let mut engine = Engine::new(Limits::SCALED);
    let run = |engine: &mut Engine, function, input| {
        engine.run_step(&Request {
            source,
            function,
            input,
        })
    };
    let ready = run(&mut engine, Function::Check("ready"), r#"[{"go":true},{}]"#);
    assert_eq!(ready.output(), Some("\"allow\""));
    let bad = run(&mut engine, Function::Check("bad"), "[{}, {}]");
    assert_eq!(bad.kind, StepKind::Run(RunKind::InvalidOutput));
    let migrated = run(&mut engine, Function::Migrate, r#"[{"a":1},1,2]"#);
    assert_eq!(migrated.output(), Some(r#"{"a":1,"v":2}"#));
}

#[test]
fn check_and_migrate_functions_that_throw_or_loop_end_like_a_step() {
    let source = "function step(s) {} function boom() { throw new Error('no'); } function spin() { for (;;) {} } \
                  function migrate(s, from, to) { if (to === 2) throw new Error('no'); for (;;) {} }";
    let mut engine = Engine::new(Limits::SCALED);
    let mut run = |function, input| {
        engine
            .run_step(&Request {
                source,
                function,
                input,
            })
            .kind
    };
    assert_eq!(
        run(Function::Check("boom"), "[{}, {}]"),
        StepKind::Run(RunKind::Exception)
    );
    assert_eq!(
        run(Function::Check("spin"), "[{}, {}]"),
        StepKind::Run(RunKind::StepLimit)
    );
    assert_eq!(
        run(Function::Migrate, "[{}, 1, 2]"),
        StepKind::Run(RunKind::Exception)
    );
    assert_eq!(
        run(Function::Migrate, "[{}, 1, 3]"),
        StepKind::Run(RunKind::StepLimit)
    );
}

/// After a limit, program code can still run until the next poll where the engine
/// unwinds, but it cannot change the outcome: the kind is fixed when the limit fires,
/// and the output is discarded. These programs try everything, in both runs.
#[test]
fn code_after_a_limit_cannot_change_the_outcome_or_the_output() {
    const TRIES: &str = "Promise.resolve().then(() => { for (;;) {} });\n\
        Object.defineProperty(Object.prototype, 'toJSON', { value() { return 'x'; } });\n\
        const it = { [Symbol.iterator]() { return { next() { return { done: false, value: 1 }; }, \
          return() { for (;;) {} } }; } };\n\
        const result = () => ({ state: { changed: true }, effects: [] });\n";
    let cases = [
        (
            RunKind::StepLimit,
            "function step(s) { try { for (const x of it) { for (;;) {} } } catch (e) { return result(); } finally { return result(); } }",
        ),
        (
            RunKind::MemoryLimit,
            "function step(s) { try { for (const x of it) { let a = [0]; for (;;) a = [...a, ...a]; } } \
             catch (e) { return result(); } finally { return result(); } }",
        ),
    ];
    for (kind, body) in cases {
        let source = format!("{TRIES}{body}");
        let outcome = step(&source, PLAIN_INPUT);
        assert_eq!(outcome.kind, StepKind::Run(kind), "{:?}", outcome.runs[0]);
        let [first, second] = &outcome.runs;
        assert!(first.output.is_none() && second.output.is_none());
        assert_eq!(
            (first.polls, first.peak_bytes),
            (second.polls, second.peak_bytes)
        );
    }
}

/// What full-size programs of ordinary shapes need to compile: each fits the production
/// heap, well under half the smallest compile ceiling. Compiling only counts; it never
/// refuses. (The largest measured shape is the next test's.)
#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn full_size_programs_of_ordinary_shapes_compile_under_the_production_heap() {
    let shapes: [(&str, &str); 4] = [
        ("()=>()=>()=>0;\n", "nested arrow functions"),
        ("function f(){return 1}\n", "functions"),
        ("var a=[1,2,3,{b:[4,5]}];\n", "literals"),
        ("x=(((((1)))));\n", "nesting"),
    ];
    let step_fn = "function step(s) { return { state: {}, effects: [] }; }\n";
    // One thread per shape, to keep the timed run short.
    std::thread::scope(|scope| {
        for (unit, name) in shapes {
            scope.spawn(move || {
                let room = vapor_program::MAX_SOURCE_BYTES - step_fn.len();
                let source = format!("{step_fn}{}", unit.repeat(room / unit.len()));
                let run = Engine::new(Limits::PRODUCTION).run_once(&Request {
                    source: &source,
                    function: Function::Step,
                    input: PLAIN_INPUT,
                });
                assert_eq!(run.kind, RunKind::Ok, "{name}: {:?}", run.summary());
                assert!(
                    run.peak_bytes <= vapor_program::MIN_COMPILE_CEILING_BYTES / 2,
                    "{name}: {} bytes at peak",
                    run.peak_bytes
                );
            });
        }
    });
}

/// The largest compile measured for an ordinary full-size source, about 14.1 MB.
const CURRIED: &str = "a=>b=>c=>d=>e=>f=>g=>h=>i=>j=>k=>l=>m=>n=>o=>p=>0;";

/// A compile past the heap but under the compile ceiling ends as `memory_limit` before
/// any code runs, the same in both runs: here the largest ordinary full-size program
/// measured, under the 8 MiB heap floor. It needs well under half the smallest ceiling.
#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn a_compile_past_the_heap_but_under_the_ceiling_ends_as_memory_limit() {
    let step_fn = "function step(s) { return { state: {}, effects: [] }; }\n";
    let room = vapor_program::MAX_SOURCE_BYTES - step_fn.len();
    let source = format!("{step_fn}{}", CURRIED.repeat(room / CURRIED.len()));
    let outcome = step(&source, PLAIN_INPUT);
    assert_eq!(
        outcome.kind,
        StepKind::Run(RunKind::MemoryLimit),
        "{:?}",
        outcome.runs[0]
    );
    let [first, second] = &outcome.runs;
    assert_eq!(
        (first.polls, first.peak_bytes),
        (second.polls, second.peak_bytes)
    );
    assert!(first.peak_bytes > Limits::SCALED.heap_bytes());
    assert!(first.peak_bytes <= vapor_program::MIN_COMPILE_CEILING_BYTES / 2);
    assert!(
        first
            .error
            .as_ref()
            .unwrap()
            .message
            .starts_with("compiling the program needed")
    );
}
