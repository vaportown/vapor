// T11: a fuel budget: warn once at 80%, stop every session and ask at 100%, and double the
// budget when the person says so.
function step(state, entry) {
  const s = { budget: 100, spent: 0, warned: false, stopped: false, sessions: [], ...state };
  if (entry.kind === "session.started") return { state: { ...s, sessions: [...s.sessions, entry.subject].sort() }, effects: [] };
  if (entry.kind === "decision.answered" && entry.body.choice === "raise") {
    return { state: { ...s, budget: s.budget * 2, warned: false, stopped: false }, effects: [] };
  }
  if (entry.kind !== "usage" || s.stopped) return { state: s, effects: [] };
  const spent = s.spent + entry.body.fuel;
  const effects = [];
  let { warned, stopped } = s;
  if (spent >= s.budget) {
    stopped = true;
    for (const session of s.sessions) effects.push({ command: "session.stop@1", args: { session } });
    effects.push({ command: "decision.ask@1", args: { question: `Spent ${spent} of ${s.budget} fuel.`, choices: ["raise", "end"] } });
  } else if (!warned && spent >= s.budget * 0.8) {
    warned = true;
    effects.push({ command: "notify@1", args: { text: `Spent ${spent} of ${s.budget} fuel.` } });
  }
  return { state: { ...s, spent, warned, stopped }, effects };
}
