// T12: run a dependency graph with at most two tasks at once; skip what depends on a
// failure; refuse a graph with a cycle.
const CAP = 2;
function findCycle(deps) {
  const mark = {};
  const visit = (t, path) => {
    if (mark[t] === "done") return null;
    if (mark[t] === "open") return [...path.slice(path.indexOf(t)), t];
    mark[t] = "open";
    for (const d of deps[t] || []) {
      const found = visit(d, [...path, t]);
      if (found) return found;
    }
    mark[t] = "done";
    return null;
  };
  for (const t of Object.keys(deps).sort()) {
    const found = visit(t, []);
    if (found) return found;
  }
  return null;
}
function schedule(s) {
  const effects = [];
  let changed = true;
  while (changed) {
    changed = false;
    for (const t of Object.keys(s.deps).sort()) {
      if (s.status[t] === "waiting" && s.deps[t].some((d) => s.status[d] === "failed" || s.status[d] === "skipped")) {
        s.status[t] = "skipped";
        changed = true;
      }
    }
  }
  const running = () => Object.values(s.status).filter((v) => v === "running").length;
  for (const t of Object.keys(s.deps).sort()) {
    if (running() >= CAP) break;
    if (s.status[t] === "waiting" && s.deps[t].every((d) => s.status[d] === "ok")) {
      s.status[t] = "running";
      effects.push({ command: "session.start@1", args: { name: t, prompt: { text: `Run task ${t}.` } }, once: `task:${t}` });
    }
  }
  const finished = Object.values(s.status).every((v) => v !== "waiting" && v !== "running");
  if (finished) effects.push({ command: "notify@1", args: { text: Object.keys(s.status).sort().map((t) => `${t}:${s.status[t]}`).join(" ") } });
  return effects;
}
function step(state, entry) {
  if (entry.kind === "plan") {
    const deps = entry.body.tasks;
    const cycle = findCycle(deps);
    if (cycle) {
      return { state: { deps: {}, status: {} }, effects: [{ command: "decision.ask@1", args: { question: `The plan has a cycle: ${cycle.join(" -> ")}.`, choices: ["fix", "end"] } }] };
    }
    const s = { deps, status: Object.fromEntries(Object.keys(deps).map((t) => [t, "waiting"])) };
    return { state: s, effects: schedule(s) };
  }
  if (entry.kind !== "task.done") return { state, effects: [] };
  const s = { deps: state.deps, status: { ...state.status, [entry.body.name]: entry.body.ok ? "ok" : "failed" } };
  return { state: s, effects: schedule(s) };
}
