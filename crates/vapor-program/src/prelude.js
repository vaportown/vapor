// The prelude runs on every fresh context before the program loads. It removes what a
// program must not reach, closes the stack-trace hook, and captures the functions the
// host uses afterwards (parse the input, call the program, serialize its result, and
// describe an error) before any program code can change the built-ins they rely on.
// It evaluates to those four functions; none of them is left on the global object.
(function () {
  "use strict";
  const G = globalThis;
  const defineProperty = Object.defineProperty;
  const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const getPrototypeOf = Object.getPrototypeOf;
  const apply = Reflect.apply;
  const parse = JSON.parse;
  const stringify = JSON.stringify;
  const isFinite = Number.isFinite;
  const MapCtor = Map;
  const mapGet = Map.prototype.get;
  const mapSet = Map.prototype.set;
  const StringCtor = String;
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
        throw new TypeError(what + " is not available in programs: there is no locale. " + instead);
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

  // Serialize once. The replacer sees each value exactly as JSON.stringify will write
  // it, so a getter cannot show one value to a check and another to the output.
  const MAX_DEPTH = 64;
  const refused = {};
  let failure;
  let depthOf;
  let parentOf;
  const fail = (key, why) => {
    failure = (key === "" ? "the result" : "the value at key " + stringify(key)) + " " + why;
    throw refused;
  };
  function replacer(key, value) {
    const type = typeof value;
    if (type === "undefined") fail(key, "is undefined");
    if (type === "function") fail(key, "is a function");
    if (type === "symbol") fail(key, "is a symbol");
    if (type === "bigint") fail(key, "is a BigInt");
    if (type === "number" && !isFinite(value)) fail(key, "is not a finite number");
    if (type === "object" && value !== null) {
      const depth = (apply(mapGet, depthOf, [this]) || 0) + 1;
      if (depth > MAX_DEPTH) fail(key, "is nested deeper than " + MAX_DEPTH + " levels");
      for (let above = this; above !== undefined; above = apply(mapGet, parentOf, [above])) {
        if (above === value) fail(key, "refers back to an object that contains it (a cycle)");
      }
      apply(mapSet, depthOf, [value, depth]);
      apply(mapSet, parentOf, [value, this]);
    }
    return value;
  }
  function serialize(result) {
    failure = undefined;
    depthOf = new MapCtor();
    parentOf = new MapCtor();
    try {
      return apply(stringify, undefined, [result, replacer]);
    } catch (e) {
      if (e === refused) return [failure];
      throw e;
    } finally {
      depthOf = undefined;
      parentOf = undefined;
    }
  }

  // Parse the input (the host has checked that it is a JSON array) and call the named
  // function with its items as arguments.
  function invoke(name, input) {
    const args = apply(parse, undefined, [input]);
    const fn = G[name];
    if (typeof fn !== "function") {
      throw new TypeError(name + " is not a function: declare function " + name + "(...) at the top level of the program");
    }
    return apply(fn, undefined, args);
  }

  // Describe a thrown value from data properties only, so no program getter runs.
  function dataProperty(value, name) {
    for (let o = value; o !== null && o !== undefined; o = getPrototypeOf(o)) {
      const d = getOwnPropertyDescriptor(o, name);
      if (d !== undefined) return "value" in d && typeof d.value === "string" ? d.value : undefined;
    }
    return undefined;
  }
  function describe(e) {
    if (e !== null && (typeof e === "object" || typeof e === "function")) {
      return [
        dataProperty(e, "name") || "",
        dataProperty(e, "message") || "a thrown object without a message",
        // The engine's own stack getter, captured before the program ran; it reads the
        // frames recorded when the error was built and runs no program code.
        (typeof e === "object" && apply(stackOf, e, [])) || "",
      ];
    }
    if (typeof e === "symbol") return ["", "a thrown symbol", ""];
    return ["", "a thrown value: " + StringCtor(e), ""];
  }

  return [invoke, serialize, describe];
})()
