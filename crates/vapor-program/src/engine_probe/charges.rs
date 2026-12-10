// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The operand-length charges: the exact steps each wrapped built-in charges on small
//! operands, the step limit each one ends at on large operands, every route a program
//! could take around a wrapper, and charges that are a pure function of the operands.

use crate::{Engine, Function, Limits, Request, Run, RunKind, StepKind};
use proptest::prelude::*;

use super::PLAIN_INPUT;

/// Operands the charge table uses, made before any charge is read.
const SETUP: &str = "\
  const t = 'a'.repeat(63) + 'b';\n\
  const p32 = 'a'.repeat(32);\n\
  const a64 = Array.from({ length: 64 }, (_, i) => i);\n\
  const o8 = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8 };\n\
  const s64 = new Set(a64);\n\
  const fn = function q() {};\n\
  const F = function () {};\n\
  const fresh = () => a64.slice();\n";

/// Each wrapped built-in on small operands, with the exact steps it charges. The rates
/// are in `docs/programs.md`: copying 4 units a step, substring search 16, converting 1,
/// normalizing 0.25, a pattern 0.5, JSON parsing 1 and writing 0.125, array items
/// 0.125, array search 0.25, split pieces 0.125, arguments 0.5,
/// and own properties 0.03125; each charge rounds down. A replacement string is applied
/// once per match in bytecode, charged for what each one copies.
const TABLE: &[(&str, u64)] = &[
    // Substring search: (scanned positions) x (needle length) / 16.
    ("t.indexOf('c')", 4),
    ("t.indexOf('ab')", 7),
    ("t.lastIndexOf('c')", 4),
    ("t.includes('c')", 4),
    ("t.startsWith(p32)", 2),
    ("t.endsWith(p32)", 2),
    // 64 scanned / 16, then 64 pieces / 0.125.
    ("t.split('a')", 4 + 512),
    // 64 scanned / 16, then the 64-unit result / 4.
    ("t.replace('b', 'c')", 4 + 16),
    // 64 scanned / 16, 63 matches / 0.125, then a 1-unit result.
    ("t.replaceAll('a', '')", 4 + 504),
    // The pattern each compiles: 2 units / 0.5.
    ("t.match('a+')", 4),
    ("t.search('a+')", 4),
    // Output units / 4.
    ("'ab'.repeat(50)", 25),
    ("'a'.padStart(100, 'xy')", 25),
    ("'a'.padEnd(100, 'xy')", 25),
    ("'a'.concat(p32, 7)", 8),
    ("t.slice(1)", 15),
    ("t.substring(0, 40)", 10),
    ("t.substr(4, 40)", 10),
    ("t.anchor('q')", 21),
    ("t.big()", 20),
    // The whole receiver, one unit a step.
    ("t.trim()", 64),
    ("t.trimStart()", 64),
    ("t.trimEnd()", 64),
    ("t.trimLeft()", 64),
    ("t.trimRight()", 64),
    ("t.toLowerCase()", 64),
    ("t.toUpperCase()", 64),
    ("t.toWellFormed()", 64),
    ("t.isWellFormed()", 64),
    ("t.normalize()", 256),
    // 64 items / 0.125, then the 181-unit result / 4.
    ("a64.join(',')", 512 + 45),
    ("a64.indexOf(70)", 256),
    ("a64.includes(70)", 256),
    ("a64.lastIndexOf(70)", 256),
    ("a64.slice(10)", 432),
    ("fresh().fill(0)", 512 + 512),
    ("fresh().fill(0, 60)", 512 + 32),
    ("fresh().splice(0, 0)", 512 + 512),
    ("a64.toSpliced(0, 1, 'x', 'y')", 528),
    ("fresh().reverse()", 512 + 512),
    ("a64.toReversed()", 512),
    ("fresh().copyWithin(0, 1)", 512 + 1024),
    ("a64.with(0, 1)", 520),
    ("fresh().shift()", 512 + 512),
    ("fresh().unshift(1, 2)", 512 + 528),
    // 64 items / 0.125. Each comparison is a metered call, charged for the shorter
    // string form / 16 (here under 16 units, so nothing more).
    ("a64.toSorted()", 512),
    ("fresh().sort()", 512 + 512),
    ("a64.toSorted((x, y) => x - y)", 512),
    // Two repeats (8 + 12), 3 items, then the two comparisons with a 32-unit form.
    ("['a'.repeat(32), 'a'.repeat(48), 'b'].sort()", 20 + 24 + 2),
    // Items / 0.25, plus items x a string needle's length / 16.
    ("a64.indexOf(5)", 256),
    // The needle's repeat (8), then 2 items and 2 x 32 units.
    ("[p32, p32].indexOf('b'.repeat(32))", 8 + 8 + 4),
    ("[p32, p32].includes('b'.repeat(32))", 8 + 8 + 4),
    ("[p32, p32].lastIndexOf('b'.repeat(32))", 8 + 8 + 4),
    // Done in bytecode, which the meter counts as it goes.
    ("a64.concat(a64)", 0),
    ("[a64, a64].flat()", 0),
    ("a64.flatMap((x) => [x])", 0),
    ("String.fromCharCode(65, 66, 67, 68)", 8),
    ("String.fromCodePoint(65, 66, 67, 68)", 8),
    ("String.raw`a${1}b`", 3),
    ("Array.from({ length: 10 })", 80),
    ("Array.from(a64)", 512),
    ("Array.from(s64)", 0),
    ("Array.of(1, 2, 3)", 6),
    ("JSON.parse('[1,2,3]')", 7),
    ("JSON.rawJSON('123')", 3),
    ("JSON.stringify(a64)", 1464),
    // Own properties / 0.03125.
    ("Object.keys(o8)", 256),
    ("Object.values(o8)", 256),
    ("Object.entries(o8)", 256),
    ("Object.getOwnPropertyNames(o8)", 256),
    ("Object.getOwnPropertySymbols(o8)", 0),
    ("Reflect.ownKeys(o8)", 256),
    ("Object.getOwnPropertyDescriptors(o8)", 256),
    ("Object.assign({}, o8)", 256),
    ("Object.assign({}, 'abcd')", 128),
    ("Object.defineProperties({}, { x: { value: 1 } })", 32),
    ("Object.create(null, { x: { value: 1 } })", 32),
    ("Object.freeze({ ...o8 })", 256),
    ("Object.seal({ ...o8 })", 256),
    ("Object.isFrozen(o8)", 256),
    ("Object.isSealed(o8)", 256),
    ("Object.isFrozen(a64)", 2048),
    // Argument lists / 0.5.
    ("Reflect.apply(fn, null, a64)", 128),
    ("Reflect.construct(F, a64)", 128),
    ("fn.apply(null, a64)", 128),
    ("fn.bind(null, 1, 2)", 4),
    ("fn.bind(null, 1, 2)(3)", 4 + 6),
    // Whole text: copying at 4, converting at 1.
    ("parseInt('   12345')", 2),
    ("parseFloat(t)", 16),
    ("Number.parseInt(t)", 16),
    ("decodeURI(t)", 64),
    ("decodeURIComponent(t)", 64),
    ("encodeURI(t)", 64),
    ("encodeURIComponent(t)", 64),
    ("Symbol.for(t)", 16),
    ("RegExp.escape(t)", 64),
    // Results written out again: output units / 4.
    ("fn.toString()", 3),
    ("Symbol('ab').toString()", 2),
    ("/ab/g.toString()", 1),
    ("new RegExp('abcd').source", 8 + 1),
    // Sets copied first: 64 items / 0.125.
    ("s64.union(new Set())", 512),
    ("s64.difference(new Set())", 512),
    ("s64.symmetricDifference(new Set())", 512),
    // Patterns compiled: (pattern + flags) / 0.5.
    ("new RegExp('ab'.repeat(8))", 4 + 32),
    ("new RegExp('ab', 'gi')", 8),
    ("RegExp('ab')", 4),
    ("/x/.compile('abcd')", 8),
];

fn probe(limits: Limits, source: &str) -> Run {
    Engine::new(limits).with_wrapper_probe().run_once(&Request {
        source,
        function: Function::Step,
        input: PLAIN_INPUT,
    })
}

/// The steps each expression of `table` charges, in one run.
fn charges(table: &[(&str, u64)]) -> Vec<u64> {
    let mut source = format!("function step(s) {{\n{SETUP}  const out = [];\n");
    for (expression, _) in table {
        source.push_str(&format!(
            "  {{ const before = charged(); {expression}; out.push(charged() - before); }}\n"
        ));
    }
    source.push_str("  return { state: { out }, effects: [] };\n}");
    let run = probe(Limits::PRODUCTION, &source);
    assert_eq!(run.kind, RunKind::Ok, "{:?}", run.error);
    let output: serde_json::Value = serde_json::from_str(run.output.as_deref().unwrap()).unwrap();
    output["state"]["out"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_u64().unwrap())
        .collect()
}

#[test]
fn each_wrapped_built_in_charges_exactly_its_operands_work() {
    let got = charges(TABLE);
    let wrong: Vec<String> = TABLE
        .iter()
        .zip(&got)
        .filter(|((_, want), got)| want != *got)
        .map(|((expression, want), got)| format!("{expression}: charged {got}, expected {want}"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Replacement strings and the matches they apply to: each `$` pattern, captures that
/// did not take part, names that are missing, empty matches, sticky and Unicode
/// patterns, string searches, and a program-defined `exec`.
const SUBSTITUTIONS: &[&str] = &[
    "'abcabc'.replace(/b/g, '[$&]')",
    "'abcabc'.replace(/(b)(c)/g, '$2$1$$')",
    "'abcabc'.replace(/(b)/g, '$0$00$01$10$1x$2')",
    "'abcabc'.replace(/(?<n>b)/g, '<$<n>>$<m>$<n')",
    "'abcabc'.replace(/b/g, '$<n>')",
    "'abcabc'.replace(/b/, \"$`|$'\")",
    "'abcabc'.replace(/c/g, \"$'$`\")",
    "'abc'.replace(/x*/g, '-$&-')",
    "'a\\u{1F600}b'.replace(/(?:)/gu, '.')",
    "'aaaa'.replace(/a/y, 'b')",
    "'aaaa'.replace(/a/gy, '$&b')",
    "'abc'.replace(/(b)|(z)/g, '[$1|$2]')",
    "'abc'.replaceAll(/b/g, '$&$&')",
    "'abcb'.replace('b', \"$`$&$'$$$1\")",
    "'abcb'.replaceAll('b', \"[$`$&$'$$$<x>]\")",
    "'abcb'.replaceAll('', '$&.')",
    "'abc'.replace(/b/g, '$')",
    "'abc'.replace(/b/g, 'x$')",
    "'abc'.replace(/b/g, '$$$')",
    "'abc'.replace(/(b)/g, '$11')",
    "'abcdefghijkl'.replace(/(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)/, '$11$10$012$99')",
    "'abc'.replace(/b/g)",
    "'abc'.replace(/b/g, 42)",
    "'abc'.replace(/b/g, { toString() { return '<$&>'; } })",
    "RegExp.prototype[Symbol.replace].call({ exec() { if (this.done) return null; this.done = true; \
     return { 0: 'b', 1: 7, length: 3, index: 1, groups: { g: { toString() { return 'G'; } } } }; }, flags: '' }, \
     'abc', '[$1|$2|$<g>|$<h>|$&]')",
    "RegExp.prototype[Symbol.replace].call({ exec() { if (this.n === 2) return null; this.n = (this.n || 0) + 1; \
     return { 0: 'x', length: 1, index: 3 - this.n }; }, flags: 'g', lastIndex: 0 }, 'abcd', \"($`|$')\")",
    "RegExp.prototype[Symbol.replace].call({ exec() { if (this.done) return null; this.done = true; \
     return { 0: 'b', length: 1, index: 9 }; }, flags: '' }, 'abc', \"$`$'\")",
    "(() => { try { return RegExp.prototype[Symbol.replace].call({ exec() { if (this.done) return null; \
     this.done = true; return { 0: 'b', length: 1, index: 1, groups: null }; }, flags: '' }, 'abc', '$<a>'); } \
     catch (e) { return e.name; } })()",
    "(() => { try { return RegExp.prototype[Symbol.replace].call({ exec() { if (this.done) return null; \
     this.done = true; return { 0: 'b', length: 1, index: 1, groups: null }; }, flags: '' }, 'abc', 'no pattern'); } \
     catch (e) { return e.name; } })()",
];

/// More captures than a call takes arguments: the engine applies the replacement
/// string to them natively, while in programs the substitution is a call, so the
/// engine refuses it with a `RangeError` (a documented deviation).
const MANY_CAPTURES: &str = "(() => { try { return RegExp.prototype[Symbol.replace].call({ exec() { \
     if (this.done) return null; this.done = true; return { 0: 'b', length: 70000, index: 1 }; }, flags: '' }, \
     'abc', '[$1]'); } catch (e) { return e.name; } })()";

/// The results of `expressions` in one program run, or in a context of the engine
/// itself, which has none of the prelude's wrappers.
fn results(expressions: &[&str], wrapped: bool) -> Vec<String> {
    let list = expressions.join(",\n");
    if wrapped {
        let source = format!(
            "function step(s) {{\n  const out = [{list}];\n  return {{ state: {{ out }}, effects: [] }};\n}}"
        );
        let run = probe(Limits::PRODUCTION, &source);
        assert_eq!(run.kind, RunKind::Ok, "{:?}", run.error);
        let output: serde_json::Value =
            serde_json::from_str(run.output.as_deref().unwrap()).unwrap();
        serde_json::from_value(output["state"]["out"].clone()).unwrap()
    } else {
        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        context.with(|ctx| {
            let text: String = ctx.eval(format!("JSON.stringify([{list}])")).unwrap();
            serde_json::from_str(&text).unwrap()
        })
    }
}

#[test]
fn a_replacement_string_gives_the_engines_own_results() {
    assert_eq!(results(SUBSTITUTIONS, true), results(SUBSTITUTIONS, false));
    assert_eq!(results(&[MANY_CAPTURES], false), ["a[]c"]);
    assert_eq!(results(&[MANY_CAPTURES], true), ["RangeError"]);
}

#[test]
fn an_array_of_property_names_is_refused_as_a_replacer() {
    let got = results(
        &[
            "(() => { try { return JSON.stringify({ a: 1 }, ['a']); } catch (e) { return e.name; } })()",
            "JSON.stringify({ a: 1, b: 2 }, (k, v) => (k === 'b' ? undefined : v))",
            "JSON.stringify({ a: 1 }, null, 1)",
        ],
        true,
    );
    assert_eq!(got, ["TypeError", "{\"a\":1}", "{\n \"a\": 1\n}"]);
}

/// Operands too long for the meter, made without a charge: a 16,777,216-unit string
/// (ropes, never written out), a 1,048,576-unit one for the results charged after the
/// call, a sparse array of length 100,000,000, a dense array of 65,535 items (the most arguments a call takes), and an
/// object and a set of 16,384.
const LONG: &str = "\
  let s = 'x'; for (let i = 0; i < 24; i++) s = s + s;\n\
  let m = 'x'; for (let i = 0; i < 20; i++) m = m + m;\n\
  const sparse = []; sparse.length = 100000000;\n\
  let d = [0]; const parts = []; for (let i = 0; i < 16; i++) { parts.push(d); d = [...d, ...d]; }\n\
  const dense = [...parts[0], ...parts[1], ...parts[2], ...parts[3], ...parts[4], ...parts[5], ...parts[6], ...parts[7], ...parts[8], ...parts[9], ...parts[10], ...parts[11], ...parts[12], ...parts[13], ...parts[14], ...parts[15]];\n\
  let small = [0]; for (let i = 0; i < 14; i++) small = [...small, ...small];\n\
  const keyed = { ...small }; const set = new Set(small.map((_, i) => i));\n";

/// Each wrapped built-in on an operand too long for the meter. Most are charged before
/// the call, so the built-in never starts; the rest (marked) are charged for the result
/// just after it.
const BOUNDS: &[&str] = &[
    "s.indexOf('y')",
    "s.lastIndexOf('y')",
    "s.includes('y')",
    "s.startsWith(s)",
    "s.endsWith(s)",
    "s.split('y')",
    "s.replace('y', '')",
    "s.replaceAll('y', '')",
    "'xx'.replace(/x/g, s)",
    "'xx'.replaceAll(/x/g, s)",
    "'xx'.replace('x', s)",
    "'xx'.replaceAll('x', s)",
    "/x/g[Symbol.replace]('xx', s)",
    "'a'.match(s)",
    "'a'.matchAll(s)",
    "'a'.search(s)",
    "s.repeat(2)",
    "'a'.padStart(s.length)",
    "'a'.padEnd(s.length)",
    "s.concat('a')",
    "m.slice(1)",     // after
    "m.substring(1)", // after
    "m.substr(1)",    // after
    "s.trim()",
    "s.trimStart()",
    "s.trimEnd()",
    "s.toLowerCase()",
    "s.toUpperCase()",
    "s.toWellFormed()",
    "s.isWellFormed()",
    "s.normalize()",
    "s.anchor('x')",
    "s.bold()",
    "sparse.join()",
    "sparse.indexOf(1)",
    "sparse.includes(1)",
    "sparse.lastIndexOf(1)",
    "[s, s].indexOf(s)",
    "[s, s].includes(s)",
    "[s, s].lastIndexOf(s)",
    "[s, s + 'y'].sort()",
    "[s, s + 'y'].toSorted()",
    "sparse.fill(1)",
    "sparse.slice()",
    "sparse.splice(0, 1)",
    "sparse.toSpliced(0, 1)",
    "sparse.reverse()",
    "sparse.toReversed()",
    "sparse.copyWithin(0, 1)",
    "sparse.with(0, 1)",
    "sparse.shift()",
    "sparse.unshift(1)",
    "sparse.sort()",
    "sparse.toSorted()",
    "sparse.concat([])",
    "sparse.flat()",
    "sparse.flatMap((x) => x)",
    "String.fromCharCode(...dense)",
    "String.fromCodePoint(...dense)",
    "String.raw({ raw: m })", // after
    "Array.from(sparse)",
    "Array.of(...dense)",
    "JSON.parse(s)",
    "JSON.rawJSON(s)",
    "JSON.stringify(m)",                 // after
    "Object.keys(keyed)",                // after
    "Object.values(keyed)",              // after
    "Object.entries(keyed)",             // after
    "Object.getOwnPropertyNames(keyed)", // after
    "Reflect.ownKeys(keyed)",            // after
    "Object.getOwnPropertyDescriptors(keyed)",
    "Object.assign({}, keyed)",
    "Object.defineProperties({}, keyed)",
    "Object.create(null, keyed)",
    "Object.freeze(keyed)",
    "Object.seal(keyed)",
    "Object.isFrozen(keyed)",
    "Object.isSealed(keyed)",
    "Reflect.apply(Math.max, null, sparse)",
    "Reflect.construct(Array, sparse)",
    "Math.max.apply(null, sparse)",
    "Math.max.bind(...dense)",
    "parseInt(s)",
    "parseFloat(s)",
    "decodeURI(s)",
    "decodeURIComponent(s)",
    "encodeURI(s)",
    "encodeURIComponent(s)",
    "Symbol.for(s)",
    "RegExp.escape(s)",
    "new RegExp(s)",
    "/x/.compile(s)",
    "set.union(set)",
    "set.difference(set)",
    "set.symmetricDifference(set)",
];

/// The smallest meter, 10 polls (about 100,000 steps), with the production heap.
fn tight() -> Limits {
    Limits::PRODUCTION.with_polls(10).unwrap()
}

/// The fixed outcome at the limit: a step limit at the call, with no output, the same in
/// both runs of the step.
fn ends_at_the_limit(setup: &str, expression: &str) -> Result<(), String> {
    let source = format!("function step(st) {{\n{setup}  return {expression};\n}}");
    let outcome = Engine::new(tight()).run_step(&Request {
        source: &source,
        function: Function::Step,
        input: PLAIN_INPUT,
    });
    let first = &outcome.runs[0];
    let error = first.error.as_ref();
    let fixed = outcome.kind == StepKind::Run(RunKind::StepLimit)
        && first.output.is_none()
        && first.polls == 11
        && error.is_some_and(|e| {
            e.message == "the step needed more than 10 polls of the meter"
                && e.line == Some(2 + setup.lines().count() as u32)
        });
    if fixed {
        Ok(())
    } else {
        Err(format!(
            "{expression}: {:?} {:?}",
            outcome.kind,
            first.summary()
        ))
    }
}

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn a_few_built_ins_end_at_the_step_limit_on_long_operands() {
    for expression in [
        "'x'.repeat(1 << 20)",
        "new Array(100000000).join()",
        "'b'.padEnd(1 << 20).indexOf('a')",
    ] {
        ends_at_the_limit("", expression).unwrap();
    }
}

#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn every_wrapped_built_in_ends_at_the_step_limit_on_long_operands() {
    let wrong: Vec<String> = BOUNDS
        .iter()
        .filter_map(|expression| ends_at_the_limit(LONG, expression).err())
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {}: {wrong:#?}",
        wrong.len(),
        BOUNDS.len()
    );
}

/// Each route a program could take to a built-in the prelude replaced, or to run the
/// built-in on operands other than the ones it was charged for. The program records
/// every failure it sees.
const BYPASS: &str = r#"function step(st) {
  const fails = [];
  const check = (what, ok) => { if (!ok) fails.push(what); };
  const threw = (f) => { try { f(); return false; } catch (e) { return e instanceof TypeError; } };
  const isOriginal = (f) => wrapperKind(f) === "original";
  const cost = (f) => { const b = charged(); f(); return charged() - b; };

  // Prototypes and constructors: every way to name a built-in gives the wrapper.
  const F = function () {};
  const routes = [
    String.prototype.repeat, "".repeat, Object.getPrototypeOf("").repeat,
    "".constructor.prototype.repeat, [].constructor.prototype.join,
    Reflect.getPrototypeOf([]).join, Reflect.get(String.prototype, "indexOf"),
    Object.getOwnPropertyDescriptor(String.prototype, "split").value,
    Object.getOwnPropertyDescriptor(RegExp.prototype, "source").get,
    /x/.constructor, Object.getPrototypeOf(/x/).constructor, Object.getPrototypeOf(/x/)[Symbol.split],
    (() => {}).bind, Object.getPrototypeOf(Object.getPrototypeOf(function* () {})).apply,
    Reflect.apply, Object.getOwnPropertyDescriptor(Reflect, "apply").value,
  ];
  for (let i = 0; i < routes.length; i++) {
    check("route " + i + " reaches an original", !isOriginal(routes[i]));
    check("route " + i + " is not the wrapper", wrapperKind(routes[i]) === "wrapped");
  }
  // Whatever the walk of every property finds is checked by the allowlist test; these
  // are the routes that only calls reach.
  let fromCaller;
  const sloppy = { toString() { try { fromCaller = sloppy.toString.caller; } catch (e) {} return "ab"; } };
  String.prototype.repeat.call(sloppy, 2);
  check("a caller is visible from a coercion", typeof fromCaller !== "function");

  // Bound functions: binding a wrapper still runs the wrapper, and the bound function
  // charges the arguments it passes on.
  const boundRepeat = String.prototype.repeat.bind("ab");
  check("a bound wrapper skips the charge", cost(() => boundRepeat(50)) === 25 + 2);
  const callRepeat = Object.getPrototypeOf(F).call.bind(String.prototype.repeat);
  check("call bound to a wrapper skips the charge", cost(() => callRepeat("ab", 50)) === 25 + 4);
  check("a bound function is an original", !isOriginal(boundRepeat));
  check("instanceof a bound class", new Map() instanceof Map.bind(null));

  // Reflect: apply, construct, and get all reach the wrapper.
  check("Reflect.apply skips the charge", cost(() => Reflect.apply(String.prototype.repeat, "ab", [50])) === 25 + 2);
  check("Reflect.construct skips the charge", cost(() => Reflect.construct(RegExp, ["abcd"])) === 8 + 2);

  // Species: a species constructor receives lengths and patterns, never an original,
  // and recompiling a pattern through it is charged.
  const seen = [];
  class A extends Array {
    static get [Symbol.species]() { return function (...args) { seen.push(...args); return []; }; }
  }
  const xs = A.from([1, 2, 3]);
  xs.slice(); xs.splice(0, 0); xs.map((x) => x); xs.filter(() => true); xs.concat([4]); xs.flat(); xs.flatMap((x) => [x]);
  class R extends RegExp {
    static get [Symbol.species]() { return function (p, f) { seen.push(p, f); return new RegExp(p, f); }; }
  }
  const comma = new R(",");
  check("split through a species skips the charge", cost(() => "a,b".split(comma)) > 0);
  check("matchAll through a species skips the charge", cost(() => "a,b".matchAll(new R(",", "g"))) > 0);
  for (let i = 0; i < seen.length; i++) check("a species sees an original", !isOriginal(seen[i]));

  // Symbol-keyed hooks: a protocol method runs as the program's own code, with the
  // program's own arguments.
  const hooked = [];
  const splitter = { [Symbol.split](s, limit) { hooked.push(s, limit); return []; } };
  "abc".split(splitter, 2);
  const replacer = { [Symbol.replace](s, r) { hooked.push(s, r); return "r"; } };
  "abc".replace(replacer, "x");
  const matcher = { [Symbol.match](s) { hooked.push(s); return null; } };
  "abc".match(matcher);
  for (let i = 0; i < hooked.length; i++) check("a hook sees an original", !isOriginal(hooked[i]));
  // BigInt is not part of the language: no route returns its constructor.
  check("a BigInt global", typeof globalThis.BigInt === "undefined" && !("BigInt" in globalThis));
  check("a BigInt typed array", !("BigInt64Array" in globalThis) && !("BigUint64Array" in globalThis));
  check("a BigInt constructor from a literal", (1n).constructor === undefined);
  check("a BigInt constructor from its prototype", Object.getPrototypeOf(1n).constructor === undefined);
  check("a BigInt constructor from a box", Object(1n).constructor === undefined);
  check("a BigInt constructor from a descriptor", Object.getOwnPropertyDescriptor(Object.getPrototypeOf(1n), "constructor").value === undefined);
  check("a BigInt constructor put back", (() => { try { Object.getPrototypeOf(1n).constructor = 1; } catch (e) {} return (1n).constructor === undefined; })());
  let protocolReads = 0;
  const notRegExp = { get [Symbol.match]() { protocolReads++; return false; }, toString() { return "a"; } };
  check("a Symbol.match getter is refused", threw(() => "abc".startsWith(notRegExp)));
  check("a Symbol.match getter is refused by RegExp", threw(() => new RegExp(notRegExp)));
  const spreads = { get [Symbol.isConcatSpreadable]() { protocolReads++; return true; }, length: 1, 0: "a" };
  check("a Symbol.isConcatSpreadable getter is refused", threw(() => [].concat(spreads)));
  check("a protocol getter ran", protocolReads === 0);
  check("a data Symbol.match is read", "abc".startsWith({ [Symbol.match]: false, toString() { return "a"; } }));
  check("a data Symbol.isConcatSpreadable is read", [].concat({ [Symbol.isConcatSpreadable]: true, length: 1, 0: "a" })[0] === "a");
  let primitiveCalls = 0;
  const count = { [Symbol.toPrimitive]() { primitiveCalls++; return 3; } };
  check("repeat with a toPrimitive count", "ab".repeat(count) === "ababab");
  check("Symbol.toPrimitive called more than once", primitiveCalls === 1);

  // Getters during coercion run once, and the built-in gets the values they gave.
  let calls = 0;
  const shifting = { toString() { calls++; return calls === 1 ? "x" : "yyyyyyyyyyyy"; } };
  check("padEnd used a second coercion", "a".padEnd(5, shifting) === "axxxx");
  check("padEnd coerced twice", calls === 1);
  calls = 0;
  const receiver = { toString() { calls++; return calls === 1 ? "ab" : "a".repeat(1000); } };
  check("repeat used a second coercion", String.prototype.repeat.call(receiver, 2) === "abab");
  check("repeat coerced its receiver twice", calls === 1);
  calls = 0;
  const growing = { valueOf() { calls++; return calls === 1 ? 2 : 1000; } };
  check("a count converted twice", "ab".repeat(growing) === "abab" && calls === 1);
  let refused = "";
  try {
    Math.max.apply(null, { get length() { return 1; } });
  } catch (e) {
    refused = e.message;
  }
  check("a length getter on an argument list", refused === "Function.prototype.apply: in programs, its \"length\" property must be data, not a getter or setter");
  refused = "";
  const lengthy = { 0: "a" };
  Object.defineProperty(lengthy, "length", { get() { return 1; } });
  try {
    Array.prototype.join.call(lengthy);
  } catch (e) {
    refused = e.message;
  }
  check("a length getter on a receiver", refused === "Array.prototype.join: in programs, its \"length\" property must be data, not a getter or setter");
  let indexReads = 0;
  Object.defineProperty(Array.prototype, 0, { get() { indexReads++; return "zz"; }, configurable: true });
  const missing = "abc".indexOf();
  const raw = String.raw({ raw: ["a"] });
  delete Array.prototype[0];
  check("an argument read through Array.prototype", indexReads === 0 && missing === -1 && raw === "a");

  // Re-entrancy: a wrapper called inside a coercion is charged on its own, and a
  // built-in replaced during a coercion does not change the call already made.
  const nested = { toString() { return "ab".repeat(10); } };
  check("a nested charge", cost(() => String.prototype.repeat.call(nested, 2)) === 5 + 10);
  const saved = String.prototype.repeat;
  const swapping = { toString() { String.prototype.repeat = () => "swapped"; return "ab"; } };
  check("a swap during coercion changed the call", saved.call(swapping, 2) === "abab");
  String.prototype.repeat = saved;
  let thrown = "";
  try {
    "ab".repeat({ valueOf() { throw new Error("from valueOf"); } });
  } catch (e) {
    thrown = e.message;
  }
  check("a throwing coercion", thrown === "from valueOf");

  // Polluting Object.prototype does not reach the descriptors the prelude uses.
  Object.defineProperty(Object.prototype, "get", { value: () => 1, configurable: true });
  Object.defineProperty(Object.prototype, "set", { __proto__: null, value: () => 1, configurable: true });
  const bound = Math.max.bind(null, 1);
  const flat = [[1], [2]].flat();
  delete Object.prototype.get;
  delete Object.prototype.set;
  check("a polluted prototype", bound(2) === 2 && flat.length === 2 && Object.getOwnPropertyDescriptor(flat, 0).value === 1);
  return { state: { fails }, effects: [] };
}"#;

#[test]
fn no_route_reaches_a_replaced_built_in_or_skips_its_charge() {
    let run = probe(Limits::PRODUCTION, BYPASS);
    assert_eq!(run.kind, RunKind::Ok, "{:?}", run.error);
    let output: serde_json::Value = serde_json::from_str(run.output.as_deref().unwrap()).unwrap();
    assert_eq!(output["state"]["fails"], serde_json::json!([]));
}

/// A step that charges on many paths, read on threads with different stack sizes: the
/// charge, the polls, and the result are the same on each.
#[test]
#[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
fn charges_are_the_same_whatever_the_threads_stack() {
    let mut source = format!("function step(s) {{\n{SETUP}  const out = [];\n");
    for (expression, _) in TABLE {
        source.push_str(&format!("  out.push(JSON.stringify([{expression}]));\n"));
    }
    source.push_str("  return { state: { out }, effects: [] };\n}");
    let reading = |stack: usize| {
        let source = source.clone();
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn(move || {
                let run = Engine::new(Limits::PRODUCTION).run_once(&Request {
                    source: &source,
                    function: Function::Step,
                    input: PLAIN_INPUT,
                });
                (run.kind, run.charged, run.polls, run.output_sha256)
            })
            .unwrap()
            .join()
            .unwrap()
    };
    let first = reading(1 << 20);
    assert_eq!(first.0, RunKind::Ok);
    assert!(first.1 > 0);
    for stack in [2 << 20, 8 << 20, 64 << 20] {
        assert_eq!(reading(stack), first, "a {stack}-byte stack");
    }
}

/// Expressions whose operand length is `n`, for the property below.
const SIZED: &[&str] = &[
    "'ab'.repeat(n)",
    "'a'.repeat(n).indexOf('b')",
    "'a'.repeat(n).split('')",
    "'a'.repeat(n).replaceAll('a', 'bb')",
    "'a'.padEnd(n, 'xy')",
    "'x'.repeat(n).toUpperCase()",
    "Array.from({ length: n }, (_, i) => i).join()",
    "new Array(n).fill(0)",
    "Array.from({ length: n }, (_, i) => n - i).toSorted()",
    "JSON.stringify(Array.from({ length: n }, (_, i) => i))",
    "JSON.parse(JSON.stringify(Array.from({ length: n }, (_, i) => i)))",
    "Object.keys(Array.from({ length: n }, (_, i) => i))",
    "Math.max.apply(null, new Array(n).fill(1))",
    "new RegExp('a'.repeat(n))",
];

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    /// The total charge never falls as an operand grows.
    #[test]
    #[ignore = "long run: scripts/check-budgets.sh runs it after the timed run"]
    fn total_charge_never_falls_as_an_operand_grows(
        lengths in proptest::collection::vec(0u32..3000, 2..6),
    ) {
        let mut lengths = lengths;
        lengths.sort_unstable();
        let mut source = String::from("function step(s) {\n  const out = [];\n");
        for n in &lengths {
            source.push_str("  {\n    const row = [];\n");
            for expression in SIZED {
                source.push_str(&format!(
                    "    {{ const n = {n}; const before = charged(); {expression}; row.push(charged() - before); }}\n"
                ));
            }
            source.push_str("    out.push(row);\n  }\n");
        }
        source.push_str("  return { state: { out }, effects: [] };\n}");
        let run = probe(Limits::PRODUCTION.with_polls(2000).unwrap(), &source);
        prop_assert_eq!(run.kind, RunKind::Ok, "{:?}", run.error);
        let output: serde_json::Value = serde_json::from_str(run.output.as_deref().unwrap()).unwrap();
        let rows = output["state"]["out"].as_array().unwrap();
        for pair in rows.windows(2) {
            for (i, expression) in SIZED.iter().enumerate() {
                let (small, large) = (pair[0][i].as_u64().unwrap(), pair[1][i].as_u64().unwrap());
                prop_assert!(small <= large, "{expression}: {small} then {large} ({lengths:?})");
            }
        }
    }
}
