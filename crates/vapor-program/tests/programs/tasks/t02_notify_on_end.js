// T2: notify when a session ends, saying whether it failed.
function step(state, entry) {
  if (entry.kind !== "session.ended") return { state, effects: [] };
  const code = entry.body.exit_code;
  const text = code === 0 ? `Session ${entry.subject} finished.` : `Session ${entry.subject} failed with exit code ${code}.`;
  return { state, effects: [{ command: "notify@1", args: { text }, once: `ended:${entry.key}` }] };
}
