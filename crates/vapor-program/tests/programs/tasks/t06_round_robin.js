// T6: start each new task on the next harness in turn, skipping a harness at its limit.
const HARNESSES = ["claude", "codex", "agy"];
const LIMITS = { claude: 2, codex: 1, agy: 1 };
function step(state, entry) {
  const running = { claude: 0, codex: 0, agy: 0, ...state.running };
  const owner = { ...state.owner };
  let next = state.next || 0;
  const queue = [...(state.queue || [])];
  if (entry.kind === "session.ended" && owner[entry.subject]) {
    running[owner[entry.subject]] -= 1;
    delete owner[entry.subject];
  }
  if (entry.kind === "task.new") queue.push(entry.body.task);
  const effects = [];
  while (queue.length > 0) {
    let chosen = null;
    for (let i = 0; i < HARNESSES.length; i++) {
      const h = HARNESSES[(next + i) % HARNESSES.length];
      if (running[h] < LIMITS[h]) { chosen = h; next = (next + i + 1) % HARNESSES.length; break; }
    }
    if (chosen === null) break;
    const task = queue.shift();
    running[chosen] += 1;
    owner[`session/${task}`] = chosen;
    effects.push({ command: "session.start@1", args: { harness: chosen, name: task, prompt: { text: `Do ${task}.` } }, once: `start:${task}` });
  }
  return { state: { running, owner, next, queue }, effects };
}
