// T5: answer approvals by command prefix; leave anything else to the person.
const ALLOW = ["git status", "git diff", "cargo test"];
const DENY = ["rm -rf", "git push --force"];
function step(state, entry) {
  if (entry.kind !== "decision.asked" || entry.body.kind !== "approval") return { state, effects: [] };
  const command = entry.body.command.trim();
  const starts = (p) => command === p || command.startsWith(p + " ");
  const choice = DENY.some(starts) ? "deny" : ALLOW.some(starts) ? "allow" : null;
  if (choice === null) return { state, effects: [] };
  const answered = (state.answered || 0) + 1;
  return { state: { answered }, effects: [{ command: "decision.answer@1", args: { decision: entry.body.id, choice } }] };
}
