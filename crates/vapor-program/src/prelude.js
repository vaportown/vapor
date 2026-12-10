// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// The prelude runs on every fresh context before the program is compiled. It removes
// what a program must not reach, closes the stack-trace hook, and captures the
// intrinsics the host's own work relies on, before any program code can change them.
//
// The host's functions never call or coerce a program value. They read own data
// properties only, through descriptors, and walk prototype chains themselves. There is
// no Proxy in the context, so reading a descriptor runs no program code either. The one
// engine operation that looks up a prototype chain, the generic brand
// (Object.prototype.toString), is used only on a chain no program can reach (see write).
//
// It also replaces the built-ins whose work grows with their operands' length, and that
// the engine does in one native call without polling the meter, with wrappers that
// charge the meter for that work (see "Operand-length charges" below).
//
// It evaluates to [invoke, serialize, describe, stackOf, fuel, wrapperKind, charged]
// (the last two for tests only); none is left on the global object.
(function () {
  "use strict";
  const G = globalThis;
  const ObjectProto = Object.prototype;
  const ArrayProto = Array.prototype;
  const defineProperty = Object.defineProperty;
  const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const getPrototypeOf = Object.getPrototypeOf;
  const hasOwn = Object.hasOwn;
  const ownKeys = Reflect.ownKeys;
  const apply = Reflect.apply;
  const isArray = Array.isArray;
  const parse = JSON.parse;
  const stringify = JSON.stringify;
  const isFinite = Number.isFinite;
  const StringCtor = String;
  const TypeErrorCtor = TypeError;
  const slice = String.prototype.slice;
  const isWellFormed = String.prototype.isWellFormed;
  const objectToString = ObjectProto.toString;
  const toStringTag = Symbol.toStringTag;
  const stackOf = getOwnPropertyDescriptor(Error.prototype, "stack").get;

  // Compilers, timers, weak references, and engine extras a program has no use for.
  for (const name of [
    "eval", "queueMicrotask", "escape", "unescape", "WeakMap", "WeakSet",
    "DisposableStack", "AsyncDisposableStack", "InternalError",
  ]) {
    delete G[name];
  }

  // No route to a compiler: every function kind's constructor is gone.
  const functionPrototypes = [
    Function.prototype,
    getPrototypeOf(function* () {}),
    getPrototypeOf(async function () {}),
    getPrototypeOf(async function* () {}),
  ];
  for (const proto of functionPrototypes) {
    defineProperty(proto, "constructor", { value: undefined, writable: false, enumerable: false, configurable: false });
  }
  G.Function = undefined;

  // No randomness.
  delete Math.random;

  // Locale-dependent output would read like real formatting without being it.
  const localeRefusal = (what, instead) => {
    const refuse = {
      [what]() {
        throw new TypeErrorCtor(what + " is not available in programs: there is no locale. " + instead);
      },
    }[what];
    return refuse;
  };
  const locale = [
    [String.prototype, "localeCompare", "Compare with < and > (code point order)."],
    [String.prototype, "toLocaleLowerCase", "Use toLowerCase."],
    [String.prototype, "toLocaleUpperCase", "Use toUpperCase."],
    [Number.prototype, "toLocaleString", "Use toString or toFixed."],
    [BigInt.prototype, "toLocaleString", "Use toString."],
    [Array.prototype, "toLocaleString", "Use join."],
    [Object.prototype, "toLocaleString", "Use String or JSON.stringify."],
  ];
  for (const [target, name, instead] of locale) {
    defineProperty(target, name, { value: localeRefusal(name, instead), writable: true, enumerable: false, configurable: true });
  }

  // BigInt is not part of the language: its arithmetic runs natively for up to minutes
  // between two polls. The engine always builds it and its parser always accepts a
  // literal, so the constructor and its typed-array kinds go, and no prototype leads
  // back to them. (Refusing a literal is the static check's job, at save.)
  for (const name of ["BigInt", "BigInt64Array", "BigUint64Array"]) {
    const ctor = G[name];
    if (ctor !== undefined) {
      defineProperty(ctor.prototype, "constructor", { value: undefined, writable: false, enumerable: false, configurable: false });
    }
    delete G[name];
  }

  // Close the stack-trace hook: QuickJS-NG calls Error.prepareStackTrace whenever an
  // error is built, including errors the engine raises after the step has returned.
  // Deleting the accessors leaves the engine's hook unset; the frozen `undefined`
  // properties keep a program from defining them again.
  for (const name of ["prepareStackTrace", "captureStackTrace", "stackTraceLimit"]) {
    delete Error[name];
    defineProperty(Error, name, { value: undefined, writable: false, enumerable: false, configurable: false });
  }

  // ---- Operand-length charges -------------------------------------------------------
  //
  // The engine polls its meter about every 10,000 backward jumps and calls, however long
  // each one takes, so one built-in call over a long string or array is one step however
  // long it runs. Each wrapper below works out, before the call, the units of work the
  // built-in will do on the operands it will receive (or, where only the result says,
  // from the result just after the call), and spends the meter for them by counting a
  // loop down in its own bytecode: one backward jump, so one step of the meter, per
  // `rate` units, rounded down. A call whose charge passes what the meter has left ends
  // the run at the step limit inside that loop, before the built-in starts.
  //
  // A wrapper converts `this` and its arguments to primitives itself, exactly once and
  // in the order the built-in would, and passes the primitives on, so the built-in runs
  // no program code to read them again. A length or a protocol flag the built-in would
  // read itself is read through descriptors (no Proxy exists, so that runs no code); a
  // getter there would run twice, so the wrapper refuses it with a TypeError. Where the
  // work cannot be known before the built-in has run program code (concat, flat,
  // flatMap, bind), the wrapper does the work itself in bytecode, which the meter counts
  // as it goes. The originals stay in this closure; nothing a program can reach refers
  // to one.
  const ArrayCtor = Array;
  const ObjectCtor = Object;
  const RegExpCtor = RegExp;
  const RegExpProto = RegExpCtor.prototype;
  const StringProto = String.prototype;
  const FunctionProto = getPrototypeOf(function () {});
  const construct = Reflect.construct;
  const iteratorSymbol = Symbol.iterator;
  const speciesSymbol = Symbol.species;
  const spreadableSymbol = Symbol.isConcatSpreadable;
  const matchSymbol = Symbol.match;
  const matchAllSymbol = Symbol.matchAll;
  const replaceSymbol = Symbol.replace;
  const searchSymbol = Symbol.search;
  const splitSymbol = Symbol.split;
  const hasInstanceSymbol = Symbol.hasInstance;
  const setPrototypeOf = Object.setPrototypeOf;
  const getterOf = (object, key) => getOwnPropertyDescriptor(object, key).get;
  const sourceOf = getterOf(RegExpProto, "source");
  const globalOf = getterOf(RegExpProto, "global");
  const MapCtor = Map;
  const mapGet = Map.prototype.get;
  const mapSet = Map.prototype.set;
  const flagGetters = [
    ["d", getterOf(RegExpProto, "hasIndices")], ["g", getterOf(RegExpProto, "global")],
    ["i", getterOf(RegExpProto, "ignoreCase")], ["m", getterOf(RegExpProto, "multiline")],
    ["s", getterOf(RegExpProto, "dotAll")], ["u", getterOf(RegExpProto, "unicode")],
    ["v", getterOf(RegExpProto, "unicodeSets")], ["y", getterOf(RegExpProto, "sticky")],
  ];
  const setSizeOf = getterOf(Set.prototype, "size");
  const stringIndexOf = StringProto.indexOf;
  const stringSlice = StringProto.slice;
  const MAX_LENGTH = 9007199254740991;
  // The engine's longest string; a longer result is a RangeError before any work.
  const MAX_STRING = 1073741823;

  // Units of work per step of the meter, by kind of work. One step of the meter costs
  // about 30 ns of bytecode; each rate comes from the measured cost of a unit of that
  // work on the slowest path of the built-ins it is used for (a sparse array or an
  // array-like object costs far more per item than a dense array), rounded to a power of
  // two towards charging more (see docs/programs.md). A rate below 1 charges several
  // steps per unit. Powers of two keep the arithmetic exact.
  const RATE_COPY = 4; // copying or appending one UTF-16 unit
  const RATE_SEARCH = 16; // one character comparison of a substring search
  const RATE_CONVERT = 1; // converting one UTF-16 unit (case, trim, URI)
  const RATE_NORMALIZE = 0.25; // normalizing one UTF-16 unit
  const RATE_PATTERN = 0.5; // compiling one character of a regular expression
  const RATE_JSON = 1; // parsing one character of JSON
  const RATE_STRINGIFY = 0.125; // writing one character of JSON
  const RATE_ITEMS = 0.125; // reading, writing, or moving one array item
  const RATE_PIECES = 0.125; // making one piece of a split or one match of replaceAll
  const RATE_ITEM_SEARCH = 0.25; // reading one array item and comparing it
  const RATE_ARGS = 0.5; // copying one argument of a call
  const RATE_KEYS = 0.03125; // listing, copying, or changing one own property
  // A search charged after the call may do at most this much work first: about what
  // one interval between two polls costs.
  const SEARCH_AFTER = RATE_SEARCH * 10000;

  // fuel[0]: the steps charged so far in this run, which the host reads.
  const fuel = [0];
  const spend = (units, rate) => {
    let n = (units - (units % rate)) / rate;
    if (!(n >= 1)) return;
    fuel[0] = fuel[0] + n;
    // One backward jump, so one step of the meter, per pass.
    do n -= 1; while (n > 0);
  };

  const isObject = (v) => (typeof v === "object" && v !== null) || typeof v === "function";
  // ToString or ToNumber of an object, which may run its own code, once; a primitive
  // is passed on as it is, since converting it runs no code.
  const stringOnce = (v) => (isObject(v) ? `${v}` : v);
  const numberOnce = (v) => (isObject(v) ? +v : v);
  // The length of a primitive's string form; 0 for a symbol, which the built-in refuses.
  const textLength = (v) => (typeof v === "string" ? v.length : typeof v === "symbol" ? 0 : `${v}`.length);
  const toInteger = (v) => {
    const n = +v;
    if (n !== n) return 0;
    if (n === Infinity || n === -Infinity) return n;
    return n - (n % 1);
  };
  const toLength = (v) => {
    const n = toInteger(v);
    return n <= 0 ? 0 : n > MAX_LENGTH ? MAX_LENGTH : n;
  };
  // A relative index as the array built-ins clamp one.
  const relative = (v, length) => {
    const n = toInteger(v);
    return n < 0 ? (length + n > 0 ? length + n : 0) : n < length ? n : length;
  };
  const refuse = (what, why) => {
    throw new TypeErrorCtor(what + ": " + why);
  };
  // RequireObjectCoercible(this), then ToString(this).
  const thisString = (t, what) => {
    if (t === null || t === undefined) refuse(what, "called on null or undefined");
    return typeof t === "string" ? t : `${t}`;
  };
  // A property a built-in would read with Get, read through descriptors from `start` up
  // its prototype chain. An accessor is refused: the built-in would call it again.
  const dataGet = (start, key, what) => {
    for (let o = start; o !== null; o = getPrototypeOf(o)) {
      const d = getOwnPropertyDescriptor(o, key);
      if (d !== undefined) {
        if (!hasOwn(d, "value")) {
          refuse(what, "in programs, its " + (typeof key === "symbol" ? "symbol-keyed property" : "\"" + key + "\" property") + " must be data, not a getter or setter");
        }
        return d.value;
      }
    }
    return undefined;
  };
  // LengthOfArrayLike as a built-in would compute it for `t` (already an object, or a
  // primitive it would box); undefined when the built-in throws for `t` itself.
  const lengthOf = (t, what) => {
    if (t === null || t === undefined) return undefined;
    if (typeof t === "string") return t.length;
    const v = dataGet(isObject(t) ? t : getPrototypeOf(t), "length", what);
    if (isObject(v)) refuse(what, "in programs, its length must be a number");
    return toLength(v);
  };
  // An argument list's length, as far as a call reads it: the engine refuses more than
  // 65,535 arguments before reading any.
  const argumentCount = (list, what) => {
    const n = lengthOf(list, what);
    return n > 65536 ? 65536 : n;
  };
  const keyCount = (o) => (isArray(o) ? ownData(o, "length") : ownKeys(o).length);
  // Whether `v` is a regular expression, by its brand: the `global` getter throws for
  // anything else, in constant time (RegExp.prototype, which it accepts, is excluded).
  const hasMatcher = (v) => {
    if (!isObject(v) || v === RegExpProto) return false;
    try {
      apply(globalOf, v, []);
      return true;
    } catch (e) {
      return false;
    }
  };
  // IsRegExp: reads Symbol.match once, as the built-ins do; a getter there is refused.
  const isRegExp = (v, what) => {
    if (!isObject(v)) return false;
    const m = dataGet(v, matchSymbol, what);
    return m !== undefined ? !!m : hasMatcher(v);
  };
  // The flags a regular expression was made with, from its own slots.
  const originalFlags = (rx) => {
    let flags = "";
    for (let i = 0; i < flagGetters.length; i++) {
      if (apply(flagGetters[i][1], rx, [])) flags += flagGetters[i][0];
    }
    return flags;
  };
  // The engine's check that a regular expression argument has the g flag.
  const requireGlobal = (v, what) => {
    if (!isRegExp(v, what)) return;
    const flags = v.flags;
    if (flags === undefined || flags === null) refuse(what, "cannot convert to object");
    if (apply(stringIndexOf, `${flags}`, ["g"]) < 0) refuse(what, "regexp must have the 'g' flag");
  };
  const searchWork = (n, m, from) => (m === 0 || n - from - m + 1 <= 0 ? 0 : (n - from - m + 1) * m);
  // A descriptor for defineProperty that no property of Object.prototype can change.
  const dataDescriptor = (value) => ({ __proto__: null, value, writable: true, enumerable: true, configurable: true });
  const createData = (target, key, value) => defineProperty(target, key, dataDescriptor(value));
  const isConstructor = (f) => {
    if (typeof f !== "function") return false;
    try {
      construct(ObjectCtor, [], f);
      return true;
    } catch (e) {
      return false;
    }
  };
  // ArraySpeciesCreate, as the standard writes it.
  const speciesCreate = (original, length, what) => {
    if (!isArray(original)) return new ArrayCtor(length);
    let C = original.constructor;
    if (isObject(C)) {
      C = C[speciesSymbol];
      if (C === null) C = undefined;
    }
    if (C === undefined) return new ArrayCtor(length);
    if (!isConstructor(C)) refuse(what, "the species is not a constructor");
    return construct(C, [length]);
  };
  const toObject = (t, what) => {
    if (t === null || t === undefined) refuse(what, "called on null or undefined");
    return apply(ObjectCtor, undefined, [t]);
  };

  const string = (t) => "String.prototype." + t;
  const strings = {
    indexOf(...a) {
      setPrototypeOf(a, null);
      const s = thisString(this, string("indexOf"));
      if (a.length > 0) a[0] = stringOnce(a[0]);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      const n = s.length;
      const m = textLength(a[0]);
      let from = toInteger(a[1]);
      from = from < 0 ? 0 : from > n ? n : from;
      const worst = searchWork(n, m, from);
      if (worst > SEARCH_AFTER) spend(worst, RATE_SEARCH);
      const r = apply(originalOf.indexOf, s, a);
      if (worst <= SEARCH_AFTER) spend(r < 0 ? worst : (r - from + 1) * m, RATE_SEARCH);
      return r;
    },
    lastIndexOf(...a) {
      setPrototypeOf(a, null);
      const s = thisString(this, string("lastIndexOf"));
      if (a.length > 0) a[0] = stringOnce(a[0]);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      const n = s.length;
      const m = textLength(a[0]);
      const p = +a[1];
      let start = p !== p ? n : toInteger(p);
      start = start < 0 ? 0 : start > n - m ? n - m : start;
      const worst = m === 0 || start < 0 ? 0 : (start + 1) * m;
      if (worst > SEARCH_AFTER) spend(worst, RATE_SEARCH);
      const r = apply(originalOf.lastIndexOf, s, a);
      if (worst <= SEARCH_AFTER) spend(r < 0 ? worst : (start - r + 1) * m, RATE_SEARCH);
      return r;
    },
    includes(...a) {
      setPrototypeOf(a, null);
      const s = thisString(this, string("includes"));
      if (isRegExp(a[0], string("includes"))) refuse(string("includes"), "regexp not supported");
      if (a.length > 0) a[0] = stringOnce(a[0]);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      // The same search as indexOf on the same primitives, which also says where it
      // stopped.
      return apply(strings.indexOf, s, [a[0], a[1]]) !== -1;
    },
    startsWith(...a) {
      setPrototypeOf(a, null);
      const s = thisString(this, string("startsWith"));
      if (isRegExp(a[0], string("startsWith"))) refuse(string("startsWith"), "regexp not supported");
      if (a.length > 0) a[0] = stringOnce(a[0]);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      spend(textLength(a[0]), RATE_SEARCH);
      return apply(originalOf.startsWith, s, a);
    },
    endsWith(...a) {
      setPrototypeOf(a, null);
      const s = thisString(this, string("endsWith"));
      if (isRegExp(a[0], string("endsWith"))) refuse(string("endsWith"), "regexp not supported");
      if (a.length > 0) a[0] = stringOnce(a[0]);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      spend(textLength(a[0]), RATE_SEARCH);
      return apply(originalOf.endsWith, s, a);
    },
    split(...a) {
      setPrototypeOf(a, null);
      if (this === null || this === undefined) refuse(string("split"), "called on null or undefined");
      if (isObject(a[0])) {
        const splitter = a[0][splitSymbol];
        if (splitter !== undefined && splitter !== null) return apply(splitter, a[0], [this, a[1]]);
      }
      const s = thisString(this, string("split"));
      if (a.length > 1) a[1] = numberOnce(a[1]);
      if (a.length > 0) a[0] = stringOnce(a[0]);
      if (a[0] !== undefined) {
        const m = textLength(a[0]);
        spend(s.length * (m > 0 ? m : 1), RATE_SEARCH);
      }
      const r = apply(originalOf.split, s, a);
      spend(r.length, RATE_PIECES);
      return r;
    },
    replace(...a) {
      setPrototypeOf(a, null);
      return replaceString(this, a, false);
    },
    replaceAll(...a) {
      setPrototypeOf(a, null);
      return replaceString(this, a, true);
    },
    match(...a) {
      setPrototypeOf(a, null);
      return matchString(this, a, matchSymbol, "match");
    },
    matchAll(...a) {
      setPrototypeOf(a, null);
      return matchString(this, a, matchAllSymbol, "matchAll");
    },
    search(...a) {
      setPrototypeOf(a, null);
      return matchString(this, a, searchSymbol, "search");
    },
    repeat(...a) {
      setPrototypeOf(a, null);
      const s = thisString(this, string("repeat"));
      if (a.length > 0) a[0] = numberOnce(a[0]);
      const count = toInteger(a[0]);
      const out = s.length * count;
      if (count >= 0 && count !== Infinity && out <= MAX_STRING) spend(out, RATE_COPY);
      return apply(originalOf.repeat, s, a);
    },
    padStart(...a) {
      setPrototypeOf(a, null);
      return pad(this, a, "padStart");
    },
    padEnd(...a) {
      setPrototypeOf(a, null);
      return pad(this, a, "padEnd");
    },
    concat(...a) {
      setPrototypeOf(a, null);
      const s = thisString(this, string("concat"));
      let out = s.length;
      for (let i = 0; i < a.length; i++) {
        a[i] = stringOnce(a[i]);
        out += textLength(a[i]);
      }
      spend(out, RATE_COPY);
      return apply(originalOf.concat, s, a);
    },
    slice(...a) {
      setPrototypeOf(a, null);
      return copyOut(this, a, "slice");
    },
    substring(...a) {
      setPrototypeOf(a, null);
      return copyOut(this, a, "substring");
    },
    substr(...a) {
      setPrototypeOf(a, null);
      return copyOut(this, a, "substr");
    },
    trim(...a) {
      setPrototypeOf(a, null);
      return wholeString(this, a, "trim");
    },
    trimStart(...a) {
      setPrototypeOf(a, null);
      return wholeString(this, a, "trimStart");
    },
    trimEnd(...a) {
      setPrototypeOf(a, null);
      return wholeString(this, a, "trimEnd");
    },
    toLowerCase(...a) {
      setPrototypeOf(a, null);
      return wholeString(this, a, "toLowerCase");
    },
    toUpperCase(...a) {
      setPrototypeOf(a, null);
      return wholeString(this, a, "toUpperCase");
    },
    toWellFormed(...a) {
      setPrototypeOf(a, null);
      return wholeString(this, a, "toWellFormed");
    },
    isWellFormed(...a) {
      setPrototypeOf(a, null);
      return wholeString(this, a, "isWellFormed");
    },
    normalize(...a) {
      setPrototypeOf(a, null);
      const s = thisString(this, string("normalize"));
      if (a.length > 0) a[0] = stringOnce(a[0]);
      spend(s.length, RATE_NORMALIZE);
      return apply(originalOf.normalize, s, a);
    },
  };
  const replaceString = (t, a, all) => {
    const what = string(all ? "replaceAll" : "replace");
    if (t === null || t === undefined) refuse(what, "cannot convert to object");
    if (isObject(a[0])) {
      if (all) requireGlobal(a[0], what);
      const replacer = a[0][replaceSymbol];
      if (replacer !== undefined && replacer !== null) return apply(replacer, a[0], [t, a[1]]);
    }
    const s = thisString(t, what);
    if (a.length > 0) a[0] = stringOnce(a[0]);
    if (typeof a[1] !== "function" && a.length > 1) a[1] = substitution(`${stringOnce(a[1])}`);
    const n = s.length;
    const m = textLength(a[0]);
    spend(searchWork(n, m, 0), RATE_SEARCH);
    if (all) {
      // Each match makes a piece of the result: count them in bytecode, which the meter
      // counts as it goes, with the scans charged above.
      if (m === 0) spend(n + 1, RATE_PIECES);
      else if (typeof a[0] === "string") {
        for (let at = apply(stringIndexOf, s, [a[0], 0]); at >= 0; at = apply(stringIndexOf, s, [a[0], at + m])) spend(1, RATE_PIECES);
      }
    }
    const r = apply(all ? originalOf.replaceAll : originalOf.replace, s, a);
    spend(r.length, RATE_COPY);
    return r;
  };
  const matchString = (t, a, symbol, name) => {
    const what = string(name);
    if (t === null || t === undefined) refuse(what, "cannot convert to object");
    if (isObject(a[0])) {
      const matcher = a[0][symbol];
      if (symbol === matchAllSymbol) requireGlobal(a[0], what);
      if (matcher !== undefined && matcher !== null) return apply(matcher, a[0], [t]);
    }
    const s = thisString(t, what);
    // The built-in compiles the argument as a pattern: charge for compiling it.
    if (a.length > 0) a[0] = stringOnce(a[0]);
    spend(a[0] === undefined ? 0 : textLength(a[0]), RATE_PATTERN);
    return apply(originalOf[name], s, a);
  };
  const pad = (t, a, name) => {
    const s = thisString(t, string(name));
    if (a.length > 0) a[0] = numberOnce(a[0]);
    const target = toInteger(a[0]);
    if (target > s.length) {
      if (a.length > 1) a[1] = stringOnce(a[1]);
      if (target <= MAX_STRING && (a[1] === undefined || textLength(a[1]) > 0)) spend(target, RATE_COPY);
    }
    return apply(originalOf[name], s, a);
  };
  const copyOut = (t, a, name) => {
    const s = thisString(t, string(name));
    if (a.length > 0) a[0] = numberOnce(a[0]);
    if (a.length > 1) a[1] = numberOnce(a[1]);
    const r = apply(originalOf[name], s, a);
    spend(r.length, RATE_COPY);
    return r;
  };
  const wholeString = (t, a, name) => {
    const s = thisString(t, string(name));
    spend(s.length, RATE_CONVERT);
    return apply(originalOf[name], s, a);
  };
  // The HTML methods of Annex B: the receiver, and an attribute that may be escaped.
  for (const [name, attribute] of [
    ["anchor", true], ["big", false], ["blink", false], ["bold", false], ["fixed", false],
    ["fontcolor", true], ["fontsize", true], ["italics", false], ["link", true],
    ["small", false], ["strike", false], ["sub", false], ["sup", false],
  ]) {
    strings[name] = {
      [name](...a) {
        setPrototypeOf(a, null);
        const s = thisString(this, string(name));
        let out = s.length + 16;
        if (attribute) {
          if (a.length > 0) a[0] = stringOnce(a[0]);
          out += 6 * textLength(a[0]);
        }
        spend(out, RATE_COPY);
        return apply(originalOf[name], s, a);
      },
    }[name];
  }

  const array = (t) => "Array.prototype." + t;
  // Searching `count` items for `needle`: each item read, and, for a string needle, each
  // item compared with it, which costs at most the needle's length (two strings of
  // different lengths differ at once).
  const searchItems = (count, needle) => {
    spend(count, RATE_ITEM_SEARCH);
    if (typeof needle === "string") spend(count * needle.length, RATE_SEARCH);
  };
  // The receiver's length, read after the arguments are converted, as the built-in will
  // read it: nothing runs between the two reads.
  const arrays = {
    join(...a) {
      setPrototypeOf(a, null);
      if (a.length > 0) a[0] = stringOnce(a[0]);
      const n = lengthOf(this, array("join"));
      if (n === undefined) return apply(originalOf.join, this, a);
      spend(n, RATE_ITEMS);
      const r = apply(originalOf.join, this, a);
      spend(r.length, RATE_COPY);
      return r;
    },
    indexOf(...a) {
      setPrototypeOf(a, null);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      const n = lengthOf(this, array("indexOf"));
      if (n !== undefined) searchItems(n - relative(a[1], n), a[0]);
      return apply(originalOf.arrayIndexOf, this, a);
    },
    includes(...a) {
      setPrototypeOf(a, null);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      const n = lengthOf(this, array("includes"));
      if (n !== undefined) searchItems(n - relative(a[1], n), a[0]);
      return apply(originalOf.arrayIncludes, this, a);
    },
    lastIndexOf(...a) {
      setPrototypeOf(a, null);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      const n = lengthOf(this, array("lastIndexOf"));
      if (n !== undefined) {
        const from = a.length > 1 ? toInteger(a[1]) : n - 1;
        const k = from >= 0 ? (from < n - 1 ? from : n - 1) : n + from;
        searchItems(k + 1, a[0]);
      }
      return apply(originalOf.arrayLastIndexOf, this, a);
    },
    fill(...a) {
      setPrototypeOf(a, null);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      if (a.length > 2) a[2] = numberOnce(a[2]);
      const n = lengthOf(this, array("fill"));
      if (n !== undefined) {
        const k = relative(a[1], n);
        const end = a[2] === undefined ? n : relative(a[2], n);
        spend(end - k, RATE_ITEMS);
      }
      return apply(originalOf.fill, this, a);
    },
    slice(...a) {
      setPrototypeOf(a, null);
      if (a.length > 0) a[0] = numberOnce(a[0]);
      if (a.length > 1) a[1] = numberOnce(a[1]);
      const n = lengthOf(this, array("slice"));
      if (n !== undefined) {
        const k = relative(a[0], n);
        const end = a[1] === undefined ? n : relative(a[1], n);
        spend(end - k, RATE_ITEMS);
      }
      return apply(originalOf.arraySlice, this, a);
    },
    splice(...a) {
      setPrototypeOf(a, null);
      return wholeArray(this, a, "splice", 2);
    },
    toSpliced(...a) {
      setPrototypeOf(a, null);
      return wholeArray(this, a, "toSpliced", 2);
    },
    reverse(...a) {
      setPrototypeOf(a, null);
      return wholeArray(this, a, "reverse", 0);
    },
    toReversed(...a) {
      setPrototypeOf(a, null);
      return wholeArray(this, a, "toReversed", 0);
    },
    copyWithin(...a) {
      setPrototypeOf(a, null);
      return wholeArray(this, a, "copyWithin", 3, 2);
    },
    with(...a) {
      setPrototypeOf(a, null);
      return wholeArray(this, a, "with", 1);
    },
    shift(...a) {
      setPrototypeOf(a, null);
      return wholeArray(this, a, "shift", 0);
    },
    unshift(...a) {
      setPrototypeOf(a, null);
      return wholeArray(this, a, "unshift", 0);
    },
    sort(...a) {
      setPrototypeOf(a, null);
      return sortArray(this, a, "sort");
    },
    toSorted(...a) {
      setPrototypeOf(a, null);
      return sortArray(this, a, "toSorted");
    },
    // The standard's algorithm, in bytecode: each item it reads is metered as it goes.
    concat(...items) {
      setPrototypeOf(items, null);
      const what = array("concat");
      const O = toObject(this, what);
      const A = speciesCreate(O, 0, what);
      const d = dataDescriptor(undefined);
      let n = 0;
      for (let i = -1; i < items.length; i++) {
        const E = i < 0 ? O : items[i];
        let spreadable = false;
        if (isObject(E)) {
          const flag = dataGet(E, spreadableSymbol, what);
          spreadable = flag !== undefined ? !!flag : isArray(E);
        }
        if (spreadable) {
          const length = toLength(E.length);
          if (n + length > MAX_LENGTH) refuse(what, "the result would be too long");
          for (let k = 0; k < length; k++, n++) {
            if (k in E) {
              d.value = E[k];
              defineProperty(A, n, d);
            }
          }
        } else {
          if (n >= MAX_LENGTH) refuse(what, "the result would be too long");
          d.value = E;
          defineProperty(A, n, d);
          n++;
        }
      }
      A.length = n;
      return A;
    },
    flat(...a) {
      setPrototypeOf(a, null);
      const what = array("flat");
      const O = toObject(this, what);
      const length = toLength(O.length);
      let depth = 1;
      if (a[0] !== undefined) {
        depth = toInteger(numberOnce(a[0]));
        if (depth < 0) depth = 0;
      }
      const A = speciesCreate(O, 0, what);
      flatten(A, O, length, 0, depth, undefined, undefined, what);
      return A;
    },
    flatMap(...a) {
      setPrototypeOf(a, null);
      const what = array("flatMap");
      const O = toObject(this, what);
      const length = toLength(O.length);
      if (typeof a[0] !== "function") refuse(what, "the mapper is not a function");
      const A = speciesCreate(O, 0, what);
      flatten(A, O, length, 0, 1, a[0], a[1], what);
      return A;
    },
  };
  // `weight`: units per item (copyWithin reads and then writes or deletes each one).
  const wholeArray = (t, a, name, numbers, weight) => {
    for (let i = 0; i < numbers && i < a.length; i++) a[i] = numberOnce(a[i]);
    const n = lengthOf(t, array(name));
    if (n !== undefined) spend((weight === undefined ? 1 : weight) * n + (a.length > numbers ? a.length - numbers : 0), RATE_ITEMS);
    return apply(originalOf[name], t, a);
  };
  // The built-in collects the items natively (a sparse array's whole length), then
  // compares. Without a comparator, it is given one that compares exactly as the default
  // does (string forms, in code units, each item converted once), so each comparison is a
  // metered call, charged for the units it compares.
  const sortArray = (t, a, name) => {
    const n = lengthOf(t, array(name));
    if (n !== undefined) spend(n, RATE_ITEMS);
    if (a[0] !== undefined) return apply(originalOf[name], t, a);
    const converted = new MapCtor();
    const form = (v) => {
      if (typeof v === "string") return v;
      if (!isObject(v)) return `${v}`;
      let s = apply(mapGet, converted, [v]);
      if (s === undefined) {
        s = `${v}`;
        apply(mapSet, converted, [v, s]);
      }
      return s;
    };
    const compare = (x, y) => {
      const xs = form(x);
      const ys = form(y);
      spend(xs.length < ys.length ? xs.length : ys.length, RATE_SEARCH);
      return xs < ys ? -1 : xs > ys ? 1 : 0;
    };
    return apply(originalOf[name], t, [compare]);
  };
  function flatten(target, source, length, start, depth, mapper, thisArg, what) {
    let t = start;
    for (let i = 0; i < length; i++) {
      if (!(i in source)) continue;
      let e = source[i];
      if (mapper !== undefined) e = apply(mapper, thisArg, [e, i, source]);
      if (depth > 0 && isArray(e)) {
        t = flatten(target, e, toLength(e.length), t, depth - 1, undefined, undefined, what);
      } else {
        if (t >= MAX_LENGTH) refuse(what, "the result would be too long");
        createData(target, t, e);
        t++;
      }
    }
    return t;
  }

  const statics = {
    fromCharCode(...a) {
      setPrototypeOf(a, null);
      spend(a.length, RATE_ARGS);
      return apply(originalOf.fromCharCode, this, a);
    },
    fromCodePoint(...a) {
      setPrototypeOf(a, null);
      spend(a.length, RATE_ARGS);
      return apply(originalOf.fromCodePoint, this, a);
    },
    raw(...a) {
      setPrototypeOf(a, null);
      const r = apply(originalOf.raw, this, a);
      spend(r.length, RATE_CONVERT);
      return r;
    },
    from(...a) {
      setPrototypeOf(a, null);
      // The iterator path calls `next` once per item, which the meter counts, except
      // for an array or a string, which the engine copies without a poll; an array-like
      // is read item by item without a poll too. Those are charged their length.
      const items = a[0];
      if (items !== null && items !== undefined && (a[1] === undefined || typeof a[1] === "function")) {
        const iterate = dataGet(isObject(items) ? items : getPrototypeOf(items), iteratorSymbol, "Array.from");
        if (iterate === undefined || iterate === null || isArray(items) || typeof items === "string") {
          spend(lengthOf(items, "Array.from"), RATE_ITEMS);
        }
      }
      return apply(originalOf.from, this, a);
    },
    of(...a) {
      setPrototypeOf(a, null);
      spend(a.length, RATE_ARGS);
      return apply(originalOf.of, this, a);
    },
    parse(...a) {
      setPrototypeOf(a, null);
      if (a.length > 0) a[0] = stringOnce(a[0]);
      spend(textLength(a[0]), RATE_JSON);
      return apply(originalOf.parse, this, a);
    },
    rawJSON(...a) {
      setPrototypeOf(a, null);
      if (a.length > 0) a[0] = stringOnce(a[0]);
      spend(textLength(a[0]), RATE_JSON);
      return apply(originalOf.rawJSON, this, a);
    },
    stringify(...a) {
      setPrototypeOf(a, null);
      // The engine filters by an array of names with a search per name and per object
      // written, natively: refused (a function replacer can filter instead).
      if (isArray(a[1])) refuse("JSON.stringify", "in programs, the replacer must be a function or omitted; an array of property names is not available");
      const r = apply(originalOf.stringify, this, a);
      if (typeof r === "string") spend(r.length, RATE_STRINGIFY);
      return r;
    },
    keys(...a) {
      setPrototypeOf(a, null);
      return listed(this, a, "keys");
    },
    values(...a) {
      setPrototypeOf(a, null);
      return listed(this, a, "values");
    },
    entries(...a) {
      setPrototypeOf(a, null);
      return listed(this, a, "entries");
    },
    getOwnPropertyNames(...a) {
      setPrototypeOf(a, null);
      return listed(this, a, "getOwnPropertyNames");
    },
    getOwnPropertySymbols(...a) {
      setPrototypeOf(a, null);
      return listed(this, a, "getOwnPropertySymbols");
    },
    ownKeys(...a) {
      setPrototypeOf(a, null);
      return listed(this, a, "ownKeys");
    },
    getOwnPropertyDescriptors(...a) {
      setPrototypeOf(a, null);
      if (isObject(a[0])) spend(keyCount(a[0]), RATE_KEYS);
      return apply(originalOf.getOwnPropertyDescriptors, this, a);
    },
    assign(...a) {
      setPrototypeOf(a, null);
      let count = 0;
      for (let i = 1; i < a.length; i++) {
        const source = a[i];
        if (typeof source === "string") count += source.length;
        else if (isObject(source)) count += keyCount(source);
      }
      spend(count, RATE_KEYS);
      return apply(originalOf.assign, this, a);
    },
    defineProperties(...a) {
      setPrototypeOf(a, null);
      if (isObject(a[1])) spend(ownKeys(a[1]).length, RATE_KEYS);
      return apply(originalOf.defineProperties, this, a);
    },
    create(...a) {
      setPrototypeOf(a, null);
      if (isObject(a[1])) spend(ownKeys(a[1]).length, RATE_KEYS);
      return apply(originalOf.create, this, a);
    },
    freeze(...a) {
      setPrototypeOf(a, null);
      return wholeObject(this, a, "freeze");
    },
    seal(...a) {
      setPrototypeOf(a, null);
      return wholeObject(this, a, "seal");
    },
    isFrozen(...a) {
      setPrototypeOf(a, null);
      return wholeObject(this, a, "isFrozen");
    },
    isSealed(...a) {
      setPrototypeOf(a, null);
      return wholeObject(this, a, "isSealed");
    },
    // The argument list a call is given: read item by item without a poll.
    apply(...a) {
      setPrototypeOf(a, null);
      if (isObject(a[2])) spend(argumentCount(a[2], "Reflect.apply"), RATE_ARGS);
      return apply(originalOf.reflectApply, this, a);
    },
    construct(...a) {
      setPrototypeOf(a, null);
      if (isObject(a[1])) spend(argumentCount(a[1], "Reflect.construct"), RATE_ARGS);
      return apply(originalOf.construct, this, a);
    },
    parseInt(...a) {
      setPrototypeOf(a, null);
      return wholeText(this, a, "parseInt", RATE_COPY);
    },
    parseFloat(...a) {
      setPrototypeOf(a, null);
      return wholeText(this, a, "parseFloat", RATE_COPY);
    },
    decodeURI(...a) {
      setPrototypeOf(a, null);
      return wholeText(this, a, "decodeURI", RATE_CONVERT);
    },
    decodeURIComponent(...a) {
      setPrototypeOf(a, null);
      return wholeText(this, a, "decodeURIComponent", RATE_CONVERT);
    },
    encodeURI(...a) {
      setPrototypeOf(a, null);
      return wholeText(this, a, "encodeURI", RATE_CONVERT);
    },
    encodeURIComponent(...a) {
      setPrototypeOf(a, null);
      return wholeText(this, a, "encodeURIComponent", RATE_CONVERT);
    },
    for(...a) {
      setPrototypeOf(a, null);
      return wholeText(this, a, "for", RATE_COPY);
    },
    escape(...a) {
      setPrototypeOf(a, null);
      if (typeof a[0] === "string") spend(a[0].length, RATE_CONVERT);
      return apply(originalOf.escape, this, a);
    },
  };
  const listed = (t, a, name) => {
    const r = apply(originalOf[name], t, a);
    spend(r.length, RATE_KEYS);
    return r;
  };
  const wholeObject = (t, a, name) => {
    if (isObject(a[0])) spend(keyCount(a[0]), RATE_KEYS);
    return apply(originalOf[name], t, a);
  };
  const wholeText = (t, a, name, rate) => {
    if (a.length > 0) a[0] = stringOnce(a[0]);
    spend(textLength(a[0]), rate);
    return apply(originalOf[name], t, a);
  };

  const methods = {
    // Function.prototype.apply: the argument list, as Reflect.apply.
    functionApply(...a) {
      setPrototypeOf(a, null);
      if (isObject(a[1])) spend(argumentCount(a[1], "Function.prototype.apply"), RATE_ARGS);
      return apply(originalOf.functionApply, this, a);
    },
    // A bound function the engine makes copies its bound arguments on every call, and
    // a chain of them copies them again at each link, between two polls. A bound
    // function made here is bytecode: each call is charged the arguments it passes on.
    bind(...a) {
      setPrototypeOf(a, null);
      const target = this;
      if (typeof target !== "function") refuse("Function.prototype.bind", "not a function");
      const thisArg = a[0];
      const bound = a.length > 1 ? apply(originalOf.arraySlice, a, [1]) : [];
      // The bound arguments and each call's arguments are arrays only this code holds,
      // with no prototype: joining them reads no property a program can set.
      setPrototypeOf(bound, null);
      spend(bound.length, RATE_ARGS);
      let length = 0;
      if (hasOwn(target, "length")) {
        const l = target.length;
        if (typeof l === "number") {
          length = l === Infinity ? Infinity : l === -Infinity ? 0 : toInteger(l) - bound.length;
          if (length < 0) length = 0;
        }
      }
      let name = target.name;
      if (typeof name !== "string") name = "";
      const call = (args) => {
        setPrototypeOf(args, null);
        spend(bound.length + args.length, RATE_ARGS);
        return apply(originalOf.arrayConcat, bound, [args]);
      };
      let f;
      if (isConstructor(target)) {
        f = function (...args) {
          if (new.target === undefined) return apply(target, thisArg, call(args));
          return construct(target, call(args), new.target === f ? target : new.target);
        };
        // No prototype of its own to speak of: `instanceof` asks the target, as it does
        // for a bound function the engine makes.
        f.prototype = undefined;
        defineProperty(f, hasInstanceSymbol, {
          __proto__: null,
          value: { [hasInstanceSymbol](v) { return v instanceof target; } }[hasInstanceSymbol],
          writable: false,
          enumerable: false,
          configurable: true,
        });
      } else {
        f = { bound(...args) { return apply(target, thisArg, call(args)); } }.bound;
      }
      defineProperty(f, "length", { __proto__: null, value: length, writable: false, enumerable: false, configurable: true });
      defineProperty(f, "name", { __proto__: null, value: "bound " + name, writable: false, enumerable: false, configurable: true });
      return f;
    },
    functionToString(...a) {
      setPrototypeOf(a, null);
      return printed(this, a, "functionToString");
    },
    errorToString(...a) {
      setPrototypeOf(a, null);
      return printed(this, a, "errorToString");
    },
    symbolToString(...a) {
      setPrototypeOf(a, null);
      return printed(this, a, "symbolToString");
    },
    regexpToString(...a) {
      setPrototypeOf(a, null);
      return printed(this, a, "regexpToString");
    },
    // Set operations copy the receiver before reading the other set.
    union(...a) {
      setPrototypeOf(a, null);
      return copiedSet(this, a, "union");
    },
    difference(...a) {
      setPrototypeOf(a, null);
      return copiedSet(this, a, "difference");
    },
    symmetricDifference(...a) {
      setPrototypeOf(a, null);
      return copiedSet(this, a, "symmetricDifference");
    },
    compile(...a) {
      setPrototypeOf(a, null);
      if (!hasMatcher(this)) return apply(originalOf.compile, this, a);
      let source = a[0];
      let flags = a[1];
      if (hasMatcher(source)) {
        if (flags !== undefined) refuse("RegExp.prototype.compile", "flags must be undefined when the pattern is a RegExp");
        flags = originalFlags(source);
        source = apply(sourceOf, source, []);
      }
      return apply(originalOf.compile, this, compiledPattern(source, flags));
    },
    // These make a new regular expression from the receiver's pattern, through its
    // species: charged for compiling that pattern.
    [splitSymbol](...a) {
      setPrototypeOf(a, null);
      return recompiled(this, a, splitSymbol, "[Symbol.split]");
    },
    [matchAllSymbol](...a) {
      setPrototypeOf(a, null);
      return recompiled(this, a, matchAllSymbol, "[Symbol.matchAll]");
    },
    // A replacement string is applied once per match, natively and without a poll: the
    // built-in is given a function that applies it instead, so each match is a metered
    // call, charged for what it copies.
    [replaceSymbol](...a) {
      setPrototypeOf(a, null);
      if (!isObject(this)) return apply(originalOf[replaceSymbol], this, a);
      a[0] = stringOnce(a[0]);
      if (typeof a[1] !== "function") a[1] = substitution(`${stringOnce(a[1])}`);
      const r = apply(originalOf[replaceSymbol], this, a);
      if (typeof r === "string") spend(r.length, RATE_COPY);
      return r;
    },
  };
  // GetSubstitution, as the engine writes it, for the replacement string `rep`. The
  // built-in calls the function with (matched, ...captures, position, string) and, when
  // the match has them, the named captures last; position is the only number.
  const substitution = (rep) => {
    const len = rep.length;
    // One scan for the first `$`, charged as a search.
    spend(len, RATE_SEARCH);
    const first = apply(stringIndexOf, rep, ["$"]);
    if (first < 0 || first + 1 >= len) {
      return (...args) => {
        // The engine converts a match's named captures to an object even when the
        // replacement never reads them.
        if (args[args.length - 1] === null) throw new TypeErrorCtor("cannot convert to object");
        spend(len, RATE_COPY);
        return rep;
      };
    }
    const sliceOf = stringSlice;
    return (...args) => {
      setPrototypeOf(args, null);
      const count = args.length;
      let end = count - 2;
      let groups;
      if (typeof args[end] !== "number") {
        end = count - 3;
        groups = args[count - 1];
        if (groups !== undefined) {
          if (groups === null) throw new TypeErrorCtor("cannot convert to object");
          groups = apply(ObjectCtor, undefined, [groups]);
        }
      }
      const matched = args[0];
      const position = args[end];
      const str = args[end + 1];
      // args[0..end) are the match and its captures.
      spend(len, RATE_COPY);
      let out = "";
      const add = (piece) => {
        spend(piece.length, RATE_COPY);
        out += piece;
      };
      let i = 0;
      for (;;) {
        let j = apply(stringIndexOf, rep, ["$", i]);
        if (j < 0 || j + 1 >= len) break;
        out += apply(sliceOf, rep, [i, j]);
        const j0 = j++;
        const c = rep[j++];
        if (c === "$") {
          out += "$";
        } else if (c === "&") {
          add(matched);
        } else if (c === "`") {
          add(apply(sliceOf, str, [0, position]));
        } else if (c === "'") {
          add(apply(sliceOf, str, [position + matched.length]));
        } else if (c >= "0" && c <= "9") {
          let k = +c;
          if (j < len) {
            const c1 = rep[j];
            if (c1 >= "0" && c1 <= "9") {
              const k1 = k * 10 + +c1;
              if (k1 >= 1 && k1 < end) {
                k = k1;
                j++;
              }
            }
          }
          if (k >= 1 && k < end) {
            if (args[k] !== undefined) add(`${args[k]}`);
          } else {
            out += apply(sliceOf, rep, [j0, j]);
          }
        } else if (c === "<" && groups !== undefined) {
          const k = apply(stringIndexOf, rep, [">", j]);
          if (k < 0) {
            out += apply(sliceOf, rep, [j0, j]);
          } else {
            const capture = groups[apply(sliceOf, rep, [j, k])];
            if (capture !== undefined) add(`${capture}`);
            j = k + 1;
          }
        } else {
          out += apply(sliceOf, rep, [j0, j]);
        }
        i = j;
      }
      return out + apply(sliceOf, rep, [i, len]);
    };
  };
  const printed = (t, a, name) => {
    const r = apply(originalOf[name], t, a);
    spend(r.length, RATE_COPY);
    return r;
  };
  const copiedSet = (t, a, name) => {
    let size;
    try {
      size = apply(setSizeOf, t, []);
    } catch (e) {
      return apply(originalOf[name], t, a);
    }
    spend(size, RATE_ITEMS);
    return apply(originalOf[name], t, a);
  };
  const recompiled = (t, a, symbol, name) => {
    if (!hasMatcher(t)) refuse("RegExp.prototype." + name, "in programs, it runs on a RegExp only");
    spend(apply(sourceOf, t, []).length, RATE_PATTERN);
    return apply(originalOf[symbol], t, a);
  };
  // The pattern and flags as strings, charged for compiling them.
  const compiledPattern = (source, flags) => {
    const p = source === undefined ? "" : stringOnce(source);
    const f = flags === undefined ? undefined : stringOnce(flags);
    spend(textLength(p) + (f === undefined ? 0 : textLength(f)), RATE_PATTERN);
    return [p, f];
  };
  // The RegExp constructor, as the standard writes it, handing the original only a
  // pattern and flags that are already strings.
  const RegExpWrapper = function RegExp(pattern, flags) {
    const patternIsRegExp = isRegExp(pattern, "RegExp");
    let newTarget = new.target;
    if (newTarget === undefined) {
      newTarget = RegExpWrapper;
      if (patternIsRegExp && flags === undefined && pattern.constructor === newTarget) return pattern;
    }
    let source = pattern;
    if (hasMatcher(pattern)) {
      source = apply(sourceOf, pattern, []);
      if (flags === undefined) flags = originalFlags(pattern);
    } else if (patternIsRegExp) {
      source = pattern.source;
      if (flags === undefined) flags = pattern.flags;
    }
    return construct(RegExpCtor, compiledPattern(source, flags), newTarget);
  };

  // Every original replaced, by where a program used to find it.
  const originalOf = {
    __proto__: null,
    arrayIndexOf: ArrayProto.indexOf,
    arrayIncludes: ArrayProto.includes,
    arrayLastIndexOf: ArrayProto.lastIndexOf,
    arraySlice: ArrayProto.slice,
    reflectApply: Reflect.apply,
    functionApply: FunctionProto.apply,
    functionToString: FunctionProto.toString,
    errorToString: Error.prototype.toString,
    symbolToString: Symbol.prototype.toString,
    regexpToString: RegExpProto.toString,
  };
  const replaced = [];
  const replacements = [];
  const install = (target, key, wrapper, as) => {
    const d = getOwnPropertyDescriptor(target, key);
    const original = d.value;
    originalOf[as === undefined ? key : as] = original;
    for (const shape of ["length", "name"]) {
      defineProperty(wrapper, shape, getOwnPropertyDescriptor(original, shape));
    }
    defineProperty(target, key, { value: wrapper, writable: d.writable, enumerable: d.enumerable, configurable: d.configurable });
    replaced[replaced.length] = original;
    replacements[replacements.length] = wrapper;
  };
  for (const key of ownKeys(strings)) install(StringProto, key, strings[key]);
  install(ArrayProto, "join", arrays.join);
  install(ArrayProto, "indexOf", arrays.indexOf, "arrayIndexOf");
  install(ArrayProto, "includes", arrays.includes, "arrayIncludes");
  install(ArrayProto, "lastIndexOf", arrays.lastIndexOf, "arrayLastIndexOf");
  install(ArrayProto, "slice", arrays.slice, "arraySlice");
  for (const key of [
    "fill", "splice", "toSpliced", "reverse", "toReversed", "copyWithin", "with", "shift",
    "unshift", "sort", "toSorted", "flat", "flatMap",
  ]) {
    install(ArrayProto, key, arrays[key]);
  }
  install(ArrayProto, "concat", arrays.concat, "arrayConcat");
  install(String, "fromCharCode", statics.fromCharCode);
  install(String, "fromCodePoint", statics.fromCodePoint);
  install(String, "raw", statics.raw);
  install(ArrayCtor, "from", statics.from);
  install(ArrayCtor, "of", statics.of);
  install(JSON, "parse", statics.parse);
  install(JSON, "rawJSON", statics.rawJSON);
  install(JSON, "stringify", statics.stringify);
  for (const key of [
    "keys", "values", "entries", "getOwnPropertyNames", "getOwnPropertySymbols",
    "getOwnPropertyDescriptors", "assign", "defineProperties", "create", "freeze", "seal",
    "isFrozen", "isSealed",
  ]) {
    install(ObjectCtor, key, statics[key]);
  }
  install(Reflect, "ownKeys", statics.ownKeys);
  install(Reflect, "apply", statics.apply, "reflectApply");
  install(Reflect, "construct", statics.construct);
  for (const key of [
    "parseInt", "parseFloat", "decodeURI", "decodeURIComponent", "encodeURI", "encodeURIComponent",
  ]) {
    install(G, key, statics[key]);
  }
  install(Symbol, "for", statics.for);
  install(RegExpCtor, "escape", statics.escape);
  install(FunctionProto, "apply", methods.functionApply, "functionApply");
  install(FunctionProto, "bind", methods.bind);
  install(FunctionProto, "toString", methods.functionToString, "functionToString");
  install(Error.prototype, "toString", methods.errorToString, "errorToString");
  install(Symbol.prototype, "toString", methods.symbolToString, "symbolToString");
  install(RegExpProto, "toString", methods.regexpToString, "regexpToString");
  install(RegExpProto, "compile", methods.compile);
  install(RegExpProto, splitSymbol, methods[splitSymbol]);
  install(RegExpProto, matchAllSymbol, methods[matchAllSymbol]);
  install(RegExpProto, replaceSymbol, methods[replaceSymbol]);
  for (const key of ["union", "difference", "symmetricDifference"]) {
    install(Set.prototype, key, methods[key]);
  }
  // The constructor: same shape as the original, the same prototype object, and every
  // static the original has.
  for (const key of ownKeys(RegExpCtor)) {
    if (key !== "prototype" && key !== "name") {
      defineProperty(RegExpWrapper, key, getOwnPropertyDescriptor(RegExpCtor, key));
    }
  }
  defineProperty(RegExpWrapper, "prototype", getOwnPropertyDescriptor(RegExpCtor, "prototype"));
  defineProperty(RegExpProto, "constructor", { value: RegExpWrapper, writable: true, enumerable: false, configurable: true });
  defineProperty(G, "RegExp", { value: RegExpWrapper, writable: true, enumerable: false, configurable: true });
  replaced[replaced.length] = RegExpCtor;
  replacements[replacements.length] = RegExpWrapper;
  // The `source` getter writes the pattern out again, escaped, on every read.
  const sourceWrapper = getterOf({
    get source() {
      const r = apply(sourceOf, this, []);
      spend(r.length, RATE_COPY);
      return r;
    },
  }, "source");
  defineProperty(sourceWrapper, "name", getOwnPropertyDescriptor(sourceOf, "name"));
  defineProperty(RegExpProto, "source", { get: sourceWrapper, set: undefined, enumerable: false, configurable: true });
  replaced[replaced.length] = sourceOf;
  replacements[replacements.length] = sourceWrapper;
  // Aliases that are the same function objects as originals: point them at the
  // wrappers too. (The allowlist test fails if any other alias of an original is left.)
  for (const [holder, key, as, wrapper] of [
    [StringProto, "trimLeft", "trimStart", strings.trimStart],
    [StringProto, "trimRight", "trimEnd", strings.trimEnd],
    [Number, "parseInt", "parseInt", statics.parseInt],
    [Number, "parseFloat", "parseFloat", statics.parseFloat],
  ]) {
    const d = getOwnPropertyDescriptor(holder, key);
    if (d.value === originalOf[as]) {
      defineProperty(holder, key, { value: wrapper, writable: d.writable, enumerable: d.enumerable, configurable: d.configurable });
    }
  }
  // For the allowlist test: whether a function is a wrapper, an original, or neither.
  const wrapperKind = (f) => {
    for (let i = 0; i < replaced.length; i++) {
      if (f === replacements[i]) return "wrapped";
      if (f === replaced[i]) return "original";
    }
    return "";
  };

  // The value of an own data property, or undefined for an accessor or no property.
  const ownData = (object, key) => {
    const d = getOwnPropertyDescriptor(object, key);
    return d !== undefined && hasOwn(d, "value") ? d.value : undefined;
  };

  // Write the result as JSON, or refuse it. Only plain data is written, exactly as it
  // is: objects whose prototype is the original Object.prototype or null, arrays whose
  // prototype is the original Array.prototype, strings, finite numbers, booleans, and
  // null. Anything JSON.stringify would drop, unwrap, or rewrite is refused instead, and
  // no getter, toJSON, or other program function is ever called.
  const MAX_DEPTH = 64;
  const MAX_UNITS = 256 * 1024;
  const refused = {};
  let failure;
  let out;
  const where = (key) => (key === "" ? "the result" : "the value at key " + stringify(key));
  const fail = (key, why) => {
    failure = where(key) + " " + why;
    throw refused;
  };
  const emit = (text) => {
    out += text;
    if (out.length > MAX_UNITS) {
      failure = "the result is more than " + MAX_UNITS + " bytes";
      throw refused;
    }
  };
  const quote = (text, key, why) => {
    if (!apply(isWellFormed, text, [])) fail(key, why);
    return stringify(text);
  };
  const LONE = " a lone surrogate (half of a UTF-16 pair), which JSON text cannot carry";
  function write(value, key, depth, path) {
    if (value === null) return emit("null");
    const type = typeof value;
    if (type === "string") return emit(quote(value, key, "contains" + LONE));
    if (type === "boolean") return emit(value ? "true" : "false");
    if (type === "number") {
      if (!isFinite(value)) fail(key, "is not a finite number");
      return emit(stringify(value));
    }
    if (type === "undefined") fail(key, "is undefined");
    if (type === "function") fail(key, "is a function");
    if (type === "symbol") fail(key, "is a symbol");
    if (type === "bigint") fail(key, "is a BigInt");
    if (depth > MAX_DEPTH) fail(key, "is nested deeper than " + MAX_DEPTH + " levels");
    for (let above = path; above !== undefined; above = above.up) {
      if (above.value === value) fail(key, "refers back to an object that contains it (a cycle)");
    }
    const array = isArray(value);
    const proto = getPrototypeOf(value);
    if (array ? proto !== ArrayProto : proto !== ObjectProto && proto !== null) {
      fail(key, "is not a plain object or array: its prototype is not Object.prototype, Array.prototype, or null (a Map, Set, class instance, or other engine object)");
    }
    const length = array ? ownData(value, "length") : 0;
    if (length * 2 > MAX_UNITS) fail(key, "has " + length + " items, more than a result of " + MAX_UNITS + " bytes can hold");
    const keys = ownKeys(value);
    const count = keys.length;
    for (let i = 0; i < count; i++) {
      if (typeof keys[i] === "symbol") fail(key, "has a symbol-keyed property, which JSON cannot carry");
    }
    // An array is recognised by the array test alone: the generic brand would read
    // Symbol.toStringTag up Array.prototype's chain, which a program can change. A
    // plain object's chain is the object itself, then Object.prototype (whose prototype
    // cannot change) or nothing; it has no own symbol keys, and serialize has checked
    // that Object.prototype has no tag, so the brand reads no accessor.
    if (!array && apply(objectToString, value, []) !== "[object Object]") {
      fail(key, "is a boxed value, an error, or another engine object, not plain data");
    }
    const inner = { value, up: path };
    if (array) {
      if (count > length + 1) fail(key, "has named properties; an array carries only its items");
      emit("[");
      for (let i = 0; i < length; i++) {
        const d = getOwnPropertyDescriptor(value, i);
        if (d === undefined) fail(key, "has a hole at index " + i + " (a sparse array)");
        if (!hasOwn(d, "value")) fail(key, "has an accessor (getter or setter) at index " + i);
        if (i > 0) emit(",");
        write(d.value, StringCtor(i), depth + 1, inner);
      }
      return emit("]");
    }
    emit("{");
    for (let i = 0; i < count; i++) {
      const name = keys[i];
      const d = getOwnPropertyDescriptor(value, name);
      if (!hasOwn(d, "value")) fail(name, "is an accessor (getter or setter); only data is written");
      if (!d.enumerable) fail(name, "is a non-enumerable property; only enumerable data is written");
      if (i > 0) emit(",");
      emit(quote(name, key, "has a key with" + LONE));
      emit(":");
      write(d.value, name, depth + 1, inner);
    }
    return emit("}");
  }
  function serialize(result) {
    failure = undefined;
    out = "";
    if (getOwnPropertyDescriptor(ObjectProto, toStringTag) !== undefined) {
      return ["the program gave Object.prototype a Symbol.toStringTag property, so its result cannot be checked"];
    }
    try {
      write(result, "", 1, undefined);
      return out;
    } catch (e) {
      if (e === refused) return [failure];
      throw e;
    } finally {
      out = undefined;
    }
  }

  // Parse the input (the host has checked that it is a JSON array) and call the named
  // function with its items as arguments. The function must be an own data property of
  // the global object, as a top-level `function` declaration makes it.
  function invoke(name, input) {
    const args = apply(parse, undefined, [input]);
    const fn = ownData(G, name);
    if (typeof fn !== "function") {
      throw new TypeErrorCtor(name + " is not a function: declare function " + name + "(...) at the top level of the program");
    }
    return apply(fn, undefined, args);
  }

  // Describe a thrown value. Its name and message are found through own data properties
  // on at most a few prototypes, only as strings, and only the start of each is kept.
  const MAX_TEXT = 2000;
  const MAX_PROTOTYPES = 16;
  const text = (value) => apply(slice, value, [0, MAX_TEXT]);
  function dataString(value, name) {
    let o = value;
    for (let n = 0; n < MAX_PROTOTYPES && o !== null; n++) {
      const d = getOwnPropertyDescriptor(o, name);
      if (d !== undefined) {
        if (!hasOwn(d, "value")) return undefined;
        return typeof d.value === "string" ? text(d.value) : undefined;
      }
      o = getPrototypeOf(o);
    }
    return undefined;
  }
  function describe(e) {
    const type = typeof e;
    if (e !== null && (type === "object" || type === "function")) {
      // The engine's own stack getter, captured above: it returns the frames recorded
      // when an error was built, or undefined for anything else.
      const stack = apply(stackOf, e, []);
      return [
        dataString(e, "name") || "",
        dataString(e, "message") || "a thrown object without a message",
        typeof stack === "string" ? stack : "",
      ];
    }
    if (type === "symbol") return ["", "a thrown symbol", ""];
    if (type === "string") return ["", "a thrown value: " + text(e), ""];
    // A number, boolean, BigInt, null, or undefined: converting it runs no program code.
    return ["", "a thrown value: " + text(StringCtor(e)), ""];
  }

  return [invoke, serialize, describe, stackOf, fuel, wrapperKind, () => fuel[0]];
})()
