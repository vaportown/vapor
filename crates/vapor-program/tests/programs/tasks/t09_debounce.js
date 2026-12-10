// T9: debounce file changes: rebuild five seconds after the last change, once.
const QUIET_MS = 5000;
function step(state, entry) {
  if (entry.kind === "file.changed") {
    const due = entry.last_at + QUIET_MS;
    return { state: { due }, effects: [{ command: "timer.set@1", args: { at: due }, once: `debounce:${due}` }] };
  }
  if (entry.kind === "timer.fired" && state.due !== undefined && entry.body.at === state.due) {
    return { state: {}, effects: [{ command: "session.prompt@1", args: { session: "session/builder", prompt: { text: "Rebuild now." } } }] };
  }
  return { state, effects: [] };
}
