// T4: retry a failed build twice, then ask the person.
function step(state, entry) {
  const tries = state.tries || 0;
  if (entry.kind === "build.passed") return { state: { tries: 0 }, effects: [] };
  if (entry.kind !== "build.failed") return { state, effects: [] };
  const next = tries + 1;
  if (next < 3) {
    return {
      state: { tries: next },
      effects: [{ command: "session.prompt@1", args: { session: entry.subject, prompt: { text: `The build failed (try ${next} of 3). Fix it and build again.` } } }],
    };
  }
  return {
    state: { tries: next },
    effects: [{ command: "decision.ask@1", args: { question: "The build failed three times. Keep trying?", choices: ["retry", "stop"] }, once: `ask:${entry.key}` }],
  };
}
