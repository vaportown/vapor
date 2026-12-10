// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

function step(state: VaporObject, entry: VaporEntry, context: VaporContext): VaporStepOutput {
  const effects: VaporEffect[] = [];
  if (entry.kind === "effect.failed" && entry.body.reason !== null) {
    const reason = entry.body.reason;
    effects.push({ command: "notify@1", args: { kind: "problem", text: typeof reason === "string" ? reason : reason.named } });
  }
  if (entry.kind === "decision.answered" && entry.body.choice === "retry") {
    effects.push({
      command: "session.start@1", once: entry.key, notify: true,
      args: { prompt: { from: "mission" }, child: { name: "next" }, continue: { $: "state.session" } },
    });
  }
  if (entry.kind === "effect.ok") state.last = entry.body.key;
  state.count = Math.min(context.planned.length, 8);
  return { state, effects };
}
const authoredStep: VaporStep = step;
const authoredCheck: VaporCheck = (state, entry) => entry.count > 1 ? "defer" : "allow";
const futureEntry: VaporEntry<"future.entry">["body"] = { flag: true };

// @ts-expect-error A program has no ambient clock.
Date.now();
// @ts-expect-error The prelude removes randomness.
Math.random();
// @ts-expect-error The authoring library hides promises.
Promise.resolve(1);
// @ts-expect-error The compiler global is disabled.
Function("return 1");
// @ts-expect-error This locale-dependent method refuses at runtime.
"abc".localeCompare("def");
// @ts-expect-error Host I/O is outside the language.
fetch("https://example.invalid");
// @ts-expect-error The program column refuses definition.change.
const forbidden: VaporEffect = { command: "definition.change@1", args: {} };
// @ts-expect-error A notification needs its kind.
const missing: VaporEffect = { command: "notify@1", args: { text: "message" } };
// @ts-expect-error Only one prompt source is admissible.
const combined: VaporEffect = { command: "session.start@1", args: { prompt: { from: "mission", text: "other" } } };
// @ts-expect-error References must name a path beneath an allowed root.
const badReference: VaporEffect = { command: "timer.cancel@1", args: { key: { $: "clock.now" } } };
// @ts-expect-error A Map cannot be returned as state across the JSON boundary.
const invalidOutput: VaporStepOutput = { state: new Map<string, string>(), effects: [] };


function inspectCurrentEntry(entry: VaporEntry) {
  if (entry.kind === "effect.ok") {
    // @ts-expect-error The current transaction emits no once field.
    entry.body.once;
  }
  if (entry.kind === "decision.answered") {
    // @ts-expect-error The current answer carries no stage.
    entry.body.stage;
  }
  if (entry.kind === "decision.expired") {
    const expired: null = entry.body;
    // @ts-expect-error An expiry has a null body.
    entry.body.decision;
  }
  if (entry.kind === "check.reported") {
    // @ts-expect-error A future catalogue shape is not a current receipt.
    entry.body.verdict;
  }
  // @ts-expect-error The step projection can omit the lane.
  const lane: string = entry.lane;
}
