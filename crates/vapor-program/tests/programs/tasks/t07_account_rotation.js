// T7: when an account hits its usage limit, move each of its sessions, in session order,
// to the first account (in name order) that still has room.
function step(state, entry) {
  const accounts = { ...state.accounts };
  const sessions = { ...state.sessions };
  if (entry.kind === "session.started") sessions[entry.subject] = entry.body.account;
  if (entry.kind === "usage.reset") accounts[entry.body.account] = "ok";
  if (entry.kind !== "usage.limit") return { state: { accounts, sessions }, effects: [] };
  const spent = entry.body.account;
  accounts[spent] = "limited";
  const free = Object.keys(accounts).sort().filter((a) => accounts[a] === "ok");
  const effects = [];
  for (const session of Object.keys(sessions).sort()) {
    if (sessions[session] !== spent) continue;
    if (free.length === 0) {
      effects.push({ command: "decision.ask@1", args: { question: `No account has room for ${session}.`, choices: ["wait", "end"] } });
      continue;
    }
    sessions[session] = free[0];
    effects.push({ command: "session.switch@1", args: { session, account: free[0] } });
  }
  return { state: { accounts, sessions }, effects };
}
