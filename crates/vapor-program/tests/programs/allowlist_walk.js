// Lists everything a program can reach from its globals and its syntax: every own
// property (names and symbols, data and accessor) of every object reachable from
// globalThis and from the intrinsics only syntax reaches, with each property's
// descriptor shape, and each object's prototype. An object reached a second time is
// listed once, at its first path, and referred to after that. A function the prelude
// put in place of a built-in is marked "wrapped", and the built-in it replaced, if the
// walk ever reached it, "ORIGINAL" (the test runs the walk with the engine's
// `wrapperKind` probe, which is not part of the snapshot).
function step(state) {
  const probe = wrapperKind;
  const seen = new Map();
  const lines = [];
  const queue = [];
  const keyName = (k) => (typeof k === "symbol" ? "[" + String(k) + "]" : k);
  const kindOf = (v) => {
    if (v === null) return "null";
    const mark = probe(v);
    return typeof v + (mark === "wrapped" ? " wrapped" : mark === "original" ? " ORIGINAL" : "");
  };
  const visit = (value, path) => {
    if ((typeof value !== "object" && typeof value !== "function") || value === null) return;
    if (seen.has(value)) return;
    seen.set(value, path);
    queue.push([value, path]);
  };
  const refer = (value) =>
    (typeof value === "object" || typeof value === "function") && value !== null && seen.has(value)
      ? " = " + seen.get(value)
      : "";

  const roots = [
    [globalThis, "globalThis"],
    [Object.getPrototypeOf(function* () {}), "%GeneratorFunction.prototype%"],
    [Object.getPrototypeOf(async function () {}), "%AsyncFunction.prototype%"],
    [Object.getPrototypeOf(async function* () {}), "%AsyncGeneratorFunction.prototype%"],
    [Object.getPrototypeOf((function* () {})()), "%GeneratorPrototype%"],
    [Object.getPrototypeOf((async function* () {})()), "%AsyncGeneratorPrototype%"],
    [Object.getPrototypeOf([][Symbol.iterator]()), "%ArrayIteratorPrototype%"],
    [Object.getPrototypeOf(new Map()[Symbol.iterator]()), "%MapIteratorPrototype%"],
    [Object.getPrototypeOf(new Set()[Symbol.iterator]()), "%SetIteratorPrototype%"],
    [Object.getPrototypeOf(""[Symbol.iterator]()), "%StringIteratorPrototype%"],
    [Object.getPrototypeOf(0n), "%BigInt.prototype%"],
    [Object.getPrototypeOf("a".matchAll(/a/g)), "%RegExpStringIteratorPrototype%"],
    [Object.getPrototypeOf([].values().map((x) => x)), "%IteratorHelperPrototype%"],
    [Object.getPrototypeOf(Iterator.from({ next() { return { done: true }; } })), "%WrapForValidIteratorPrototype%"],
    [Object.getOwnPropertyDescriptor(Object.getPrototypeOf(function () {}), "caller").get, "%ThrowTypeError%"],
    [(function () { return arguments; })(), "%SloppyArguments%"],
    [(function () { "use strict"; return arguments; })(), "%StrictArguments%"],
  ];
  for (const [value, path] of roots) visit(value, path);

  while (queue.length > 0) {
    const [object, path] = queue.shift();
    const proto = Object.getPrototypeOf(object);
    lines.push(path + " <proto> " + kindOf(proto) + refer(proto));
    visit(proto, path + ".<proto>");
    for (const key of Reflect.ownKeys(object)) {
      if (path === "globalThis" && (key === "step" || key === "wrapperKind" || key === "charged")) continue;
      const d = Object.getOwnPropertyDescriptor(object, key);
      const where = path + "." + keyName(key);
      const flags = (d.enumerable ? "e" : "-") + (d.configurable ? "c" : "-");
      if ("value" in d) {
        const shown =
          typeof d.value === "function" || (typeof d.value === "object" && d.value !== null)
            ? ""
            : typeof d.value === "string"
              ? " " + JSON.stringify(d.value)
              : " " + String(d.value);
        lines.push(where + " data " + (d.writable ? "w" : "-") + flags + " " + kindOf(d.value) + shown + refer(d.value));
        visit(d.value, where);
      } else {
        lines.push(where + " accessor " + flags + " get:" + kindOf(d.get) + refer(d.get) + " set:" + kindOf(d.set) + refer(d.set));
        visit(d.get, where + ".<get>");
        visit(d.set, where + ".<set>");
      }
    }
  }
  return { state: { lines }, effects: [] };
}
