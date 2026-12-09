// T1: count entries.
function step(state, entry) {
  return { state: { ...state, count: (state.count || 0) + 1 }, effects: [] };
}
