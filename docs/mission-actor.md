# The mission actor

Not used by the daemon yet. The crate `vapor-kernel` holds the rules of the mission actor without I/O, and its tests prove them; no binary links it. The store tables, the daemon's loop, and the routes that run it arrive in later changes.

A mission is one unit of work that Vapor runs for you: it starts sessions, watches them, reacts to what they do, and asks you when it cannot decide. The mission actor is the part that makes this survive a crash. Every reason for a mission to act is written down before anything acts on it, every action is written down before it touches anything, and every result is written down with what follows from it, so a daemon that stops at any point and starts again carries on without doing anything twice and without losing anything.

## The pieces

- **The state record.** One row per mission: its parent, whether it is kept or ephemeral (a quick prompt), its status (`active`, `paused`, `ending`, `ended`), a revision that rises by one with each step, and the state its rules keep.
- **The mailbox.** One ordered inbox per mission. A child starting, pausing, or exiting, a timer firing, a result arriving, an answer to a question, a command from you: each is an entry first. Your own commands (pause, resume, end) go on a control lane that is read before everything else.
- **The journal.** One row per step and one row per effect, beside the state record. Recovery reads it to finish or classify effects; no step reads it to decide.
- **Children.** Sessions and child missions, each a named child of exactly one mission. A child keeps its name when a native resume gives its session a new record, so its restart count follows it. Each start of a child raises its generation number, and nothing resets it; reports from an older generation are refused.

## The step

A step takes one mailbox entry and the mission's state, and returns a new state and a list of effects. It is computed outside the store's lock and committed in one transaction: the new state and revision, the consumed entry, one step row, and one row per effect. A crash before the commit leaves all of it undone and the entry waiting; the step runs again from the same state and entry and gives the same effects under the same keys.

An effect's key is its position and the mission's claim: effect `i` of step `n` under claim `c` is `c:n.i`, and its full address is `mission/<id>#fx=c:n.i`, for example `mission/<id>#fx=1:41.0`. The claim is the number of the mission's current claim by a host; it is 1 until a mission can move. A step is identified by its mission, claim, and step number, and a child mission's id is derived from the address of the effect that started it, so two hosts that start from the same state mint different children. Code that carries effects out passes that address on as its own idempotency key, so a repeat is a no-op. An effect may also carry a `once` key ("start a fix session once per pull request"); the claim is written when the effect starts, never when it is refused, and it is kept for the life of the mission.

Vapor tests what a step's handlers ask for before writing it: an effect outside the mission's grants, a start while the mission is not active, a start of a prompt or child whose earlier start is unknown, a reference to a value the entry does not have. Each of these fails that one effect, with its reason, and the step commits.

## The journal protocol

Effects that stay in the store (set state, set a timer, ask a question) run inside the step's transaction and are `ok` or `failed` when it commits. Effects that reach outside (start a session, type a prompt, stop a session, call a model) go through three writes:

1. **Planned.** The step's transaction writes the row.
2. **Started.** In one short transaction, the loop writes the row `started` before anything outside is touched. The same transaction tests again what may have changed since the step: the session is this mission's child, the mission is active for a start, no earlier effect of the same command on the same subject is unknown, and the `once` key is free.
3. **Result.** The executor's answer is written with the entry that tells the mission, in one transaction.

## The three results

| Result | Meaning | What follows |
| --- | --- | --- |
| `ok` | It happened, and the executor can tell exactly. | An entry when the step asked for one. |
| `failed` | It did not happen and can no longer happen, or it happened and failed in a way the command names. | An entry; the mission's rules decide what to do. Nothing is retried by Vapor. |
| `unknown` | The executor cannot tell. | An entry and a question to you. Never retried by Vapor. |

`failed` needs a fence. "Not taken yet" is not enough while another process can take the request later: the executor cancels the queued request by a conditional update in the same transaction, and writes `failed` only if the cancel changed a row. If a wrapper claimed it first, the result is `unknown`.

While an effect is unknown, the mission cannot start the same command on the same subject: the same session, the same child name, or the same prompt under another name. Only "it happened", "it did not", or your "retry" lifts that. "It did not" and "retry" are yours alone for any command that is not safe to repeat; a rule may say only "it happened" or "leave it unknown". Stopping a session is the one command that is safe to repeat.

## Children and the end of a mission

A child that fails may be restarted, within its limit, when it was started to be restarted and its mission is active. A child reported lost after a restart of the daemon is restarted only once its old process is observed gone; until then it stays lost and you are asked. When a mission ends, it stops its children and waits; a child that has not exited after two minutes is handed to the daemon's root supervisor with a question to you, so no child runs under an ended mission. A mission ends with its open questions withdrawn, so a late answer changes nothing. An ephemeral mission ends when its last child exits, whatever its rules say.

## Verification

Each rule has a scenario test, and a mutation check turns each rule off alone and requires some scenario to fail. Property tests check that grant containment is a partial order and that random sequences of operations keep the actor's invariants. A seeded simulation with crashes at every transaction boundary follows in the next change.
