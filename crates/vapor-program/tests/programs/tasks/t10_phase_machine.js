// T10: a phase machine: plan, build, review, done. Builds retry twice; an unknown outcome
// asks whether it happened; a review rejection goes back to build with the reasons; a
// third rejection asks the person.
const NEXT = { plan: "build", build: "review", review: "done" };
function start(phase, state, text) {
  return { command: "session.start@1", args: { name: `${phase}-${state.attempt}`, prompt: { text } }, once: `${phase}:${state.attempt}` };
}
function step(state, entry) {
  const s = { phase: "idle", attempt: 0, retries: 0, rejections: 0, ...state };
  if (entry.kind === "mission.started") {
    s.phase = "plan";
    s.attempt = 1;
    return { state: s, effects: [start("plan", s, `Plan: ${entry.body.goal}`)] };
  }
  if (entry.kind === "effect.unknown") {
    return { state: s, effects: [{ command: "decision.ask@1", args: { kind: "uncertain_outcome", question: `Did ${entry.body.command} happen?`, choices: ["it_happened", "leave_unknown"] } }] };
  }
  if (entry.kind === "decision.answered" && entry.body.choice === "stop") {
    return { state: { ...s, phase: "stopped" }, effects: [{ command: "notify@1", args: { text: "Stopped by the person." } }] };
  }
  if (entry.kind === "decision.answered" && entry.body.choice === "retry") {
    s.rejections = 0;
    s.retries = 0;
    s.attempt += 1;
    s.phase = "build";
    return { state: s, effects: [start("build", s, "Build again from the plan.")] };
  }
  if (entry.kind !== "session.ended" || !entry.subject.startsWith(`session/${s.phase}-`)) return { state: s, effects: [] };
  const ok = entry.body.exit_code === 0;
  if (s.phase === "build" && !ok) {
    if (s.retries < 2) {
      s.retries += 1;
      s.attempt += 1;
      return { state: s, effects: [start("build", s, `Build failed; retry ${s.retries}.`)] };
    }
    return { state: { ...s, phase: "blocked" }, effects: [{ command: "decision.ask@1", args: { question: "The build failed three times.", choices: ["retry", "stop"] } }] };
  }
  if (s.phase === "review" && entry.body.verdict === "rejected") {
    s.rejections += 1;
    if (s.rejections >= 3) {
      return { state: { ...s, phase: "blocked" }, effects: [{ command: "decision.ask@1", args: { question: "The review rejected the work three times.", choices: ["retry", "stop"] } }] };
    }
    s.phase = "build";
    s.attempt += 1;
    return { state: s, effects: [start("build", s, `Address the review: ${entry.body.reasons.join("; ")}`)] };
  }
  s.retries = 0;
  s.phase = NEXT[s.phase];
  if (s.phase === "done") return { state: s, effects: [{ command: "notify@1", args: { text: `Done after ${s.attempt} sessions.` } }] };
  s.attempt += 1;
  return { state: s, effects: [start(s.phase, s, s.phase === "build" ? "Build the plan." : "Review the build.")] };
}
