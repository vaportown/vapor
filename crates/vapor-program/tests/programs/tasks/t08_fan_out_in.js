// claim[program.batch]
// For each key, keep the first result in this round. Report once in input order.
function step(state, entry) {
  if (entry.kind === "fanout.start") {
    const round = (state.round || 0) + 1;
    const items = entry.body.items;
    return {
      state: { round, items, results: {}, ignored: state.ignored || 0 },
      effects: items.map((item) => ({ command: "session.start@1", args: { name: `${item}-r${round}`, prompt: { text: `Work on ${item}.` } }, once: `r${round}:${item}` })),
    };
  }
  if (entry.kind !== "fanout.result") return { state, effects: [] };
  const { round, item, value } = entry.body;
  if (round !== state.round || !state.items.includes(item) || Object.hasOwn(state.results, item)) {
    return { state: { ...state, ignored: state.ignored + 1 }, effects: [] };
  }
  const results = { ...state.results, [item]: value };
  const done = state.items.every((i) => Object.hasOwn(results, i));
  const effects = done
    ? [{ command: "notify@1", args: { text: state.items.map((i) => `${i}=${results[i]}`).join(", ") } }]
    : [];
  return { state: { ...state, results }, effects };
}
