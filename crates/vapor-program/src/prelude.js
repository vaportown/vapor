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
// It evaluates to [invoke, serialize, describe, stackOf]; none is left on the global
// object.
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

  // Close the stack-trace hook: QuickJS-NG calls Error.prepareStackTrace whenever an
  // error is built, including errors the engine raises after the step has returned.
  // Deleting the accessors leaves the engine's hook unset; the frozen `undefined`
  // properties keep a program from defining them again.
  for (const name of ["prepareStackTrace", "captureStackTrace", "stackTraceLimit"]) {
    delete Error[name];
    defineProperty(Error, name, { value: undefined, writable: false, enumerable: false, configurable: false });
  }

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

  return [invoke, serialize, describe, stackOf];
})()
