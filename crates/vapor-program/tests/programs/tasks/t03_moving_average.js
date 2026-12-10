// T3: a moving average over the last five readings, with an alert that fires once when it
// passes 80 and re-arms when it falls below 60.
function step(state, entry) {
  if (entry.kind !== "metric") return { state, effects: [] };
  const values = [...(state.values || []), entry.body.value].slice(-5);
  const average = values.reduce((a, b) => a + b, 0) / values.length;
  let armed = state.armed !== false;
  const effects = [];
  if (armed && average > 80) {
    effects.push({ command: "notify@1", args: { text: `Average ${average.toFixed(1)} is above 80.` } });
    armed = false;
  } else if (!armed && average < 60) {
    armed = true;
  }
  return { state: { values, average, armed }, effects };
}
