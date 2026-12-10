# The mission actor

Not used by the daemon yet. The crate `vapor-kernel` holds the rules of the mission actor without I/O, and its tests prove them; no binary links it. The store tables, the daemon's loop, and the routes that run it arrive in later changes.

A mission is one unit of work that Vapor runs for you: it starts sessions, watches them, reacts to what they do, and asks you when it cannot decide. The mission actor is the part that makes this survive a crash. Every reason for a mission to act is written down before anything acts on it, every action is written down before it touches anything, and every result is written down with what follows from it, so a daemon that stops at any point and starts again carries on without doing anything twice and without losing anything.

## The pieces

- **The state record.** One row per mission: its parent, whether it is kept or ephemeral (a quick prompt), its status (`active`, `paused`, `ending`, `ended`), a revision that rises with each step (by more than one when the step also writes an answer, which raises it too), and the state its rules keep.
- **The mailbox.** One ordered inbox per mission. A child starting, pausing, or exiting, a timer firing, a result arriving, an answer to a question, a command from you: each is an entry first. Your own commands (pause, resume, end) go on a control lane that is read before everything else; a paused mission reads only that lane.
- **Who an entry is from.** Each entry's issuer is set when it is admitted, from the path it arrived by: you, a session, a rule of the root mission, or the kernel itself. Nothing in an entry's content can change it, and no handler can set it. A command acts with its issuer's authority and no more.
- **The journal.** One row per step and one row per effect, beside the state record. Recovery reads it to finish or classify effects; no step reads it to decide.
- **Children.** Sessions and child missions, each a named child of exactly one mission. A child keeps its name when a native resume gives its session a new record, so its restart count follows it. Each start of a child raises its generation number, and nothing resets it; reports from an older generation are refused.

## The step

A step takes one mailbox entry and the mission's state, and returns a new state and a list of effects. It is prepared outside the store's lock and committed in one transaction: the new state and revision, the consumed entry, one step row, the child rows it changed, and one row per effect. Every transaction that writes a row a step reads (a move, the start and result of an effect, an answer, a timer, a hand-over) raises the mission's revision, and the commit writes only if the revision is still the one the step was prepared against. Otherwise it writes nothing and the step is prepared again. A crash before the commit leaves all of it undone and the entry waiting; the step runs again from the same state and entry and gives the same effects under the same keys.

An effect's key is its position and the mission's claim: effect `i` of step `n` under claim `c` is `c:n.i`, and its full address is `mission/<id>#fx=c:n.i`, for example `mission/<id>#fx=1:41.0`. The claim is the number of the mission's current claim by a host; it is 1 until a mission can move. A step is identified by its mission, claim, and step number, and a child mission's id is derived from the address of the effect that started it, so two hosts that start from the same state mint different children. Code that carries effects out passes that address on as its own idempotency key, so a repeat is a no-op. An effect may also carry a `once` key ("start a fix session once per pull request"); the claim is written when the effect starts, never when it is refused, and it is kept for the life of the mission.

Vapor tests what a step's handlers ask for before writing it: an effect outside the mission's grants (every field of a grant counts: command family, scope, harness, folder, expiry), a start while the mission is not active, a start under the name of a child that is still live, a start of a prompt or child whose earlier start is unknown, a reference to a value the entry does not have. Each of these fails that one effect, with its reason, and the step commits. The kernel stamps each effect with the stage that asked for it (a rule, the program, the manager), and the effect is checked against what the mission holds. A mission holds at most 32 grants and sits at most four levels below the root.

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

While an effect is unknown, the mission cannot start the same command on the same subject: the same session, the same child name, or the same prompt under another name. Only "it happened", "it did not", or your "retry" lifts that. "It did not" and "retry" are yours alone for any command that is not safe to repeat; a rule may say only "it happened" or "leave it unknown". Stopping a session is the one command that is safe to repeat. A result can turn unknown after its mission ended, when an effect the mission started is observed later: the question then is yours and a record only, and it offers no retry, since nothing can start again for an ended mission.

## Questions to you

A question (a Decision) goes through stages in order: the mission's rules, its program, its manager, then you. A stage answers only if the mission holds the right to decide that kind of question when the answer is written. A stage that refuses or has nothing to say passes the question on at once, so you are never locked out, and a paused or ending mission passes its questions to you. Some choices are yours alone: nothing a rule, a program, a manager, or a session sends can make them. A question has its own id; when its session moves to another mission it is withdrawn there and asked again in the new mission under a new id, from its first stage.

## Clocks

Every call takes the time from its caller, as two clocks: awake time, which stops while the machine sleeps, and calendar time. Supervision runs on awake time: the end's two timers, the lost child's hand-over, and restart windows. Calendar time is for a question's deadline, a mission's own timers, and grant expiries.

## Children and the end of a mission

Each child row names its session from the moment its start is planned, so a start still in flight when the mission ends is still found and stopped. A child that fails may be restarted only when its mission is kept and active, it was started to be restarted, and it has had fewer than its limit of restarts (three by default) in its window (an hour of awake time by default, opened at the first restart). A mission that is not kept never restarts a child. A child's generation number rises with each start and is never reset, even when its name is reused after the child moved away; reports from an older generation are refused. A start is in flight while it is planned, or started and not yet reported by its session; the step that consumes the session's own report (started or exited) writes the start's result `ok`, and the executor's later answer finds it written. At most one start of a name is in flight.

A child reported lost is never restarted until its old process is observed gone, and no question offers to restart it. In an active mission the kernel stops it and waits two minutes of awake time; if it is still lost then, it is handed to the root supervisor.

A session moves between missions only when the move names the parent it expects and the target is active or paused. A move does not yet wait for the router: an event of the child logged before the move, but not yet routed or not yet stepped, goes to the old mission, which no longer has the row, so the new mission shows the session running until it is reconciled. Refusing a move until the router has passed the child's earlier events comes with the next kernel slice.

When a mission ends, its planned starts fail, it stops its children, and it waits; a child that has not exited after two minutes is handed to the root supervisor under the name `<mission id>/<child name>`, with any entries about it that were still waiting, so no child runs under an ended mission. Entries about children that already exited are closed by the end, in the same transaction, as done with the reason `ended`; the root never steps, so it is never given them. A mission ends only when no entry about its children is waiting. It ends with its open questions withdrawn, so a late answer changes nothing. An ephemeral mission ends when its last child exits and no entry about its children waits, whatever its rules say, and one whose first start was refused or failed ends `failed` with the reason.

## Verification

What is tested, and nothing more:

- Each rule has a scenario test, and a mutation check turns each of the 49 rules off alone and requires some scenario to fail.
- An interleaving test prepares a step, runs another operation, then commits, for every pair of 21 operations from three starting states, and checks the invariants after the commit and once everything is at rest. With the conditional commit turned off, it fails.
- A property test runs random sequences of those operations over two missions, kept or not, and checks the same invariants after each: revisions never fall, one live parent per session, every child row has a session, generations never fall, no live child under an ended mission, at most one start of a name in flight, no restart in a mission that is not kept, no start planned in an ending mission, one record per question and re-open, no question held by a stage that cannot answer, and no entry waiting in an ended mission.
- Property tests check that grant containment is a partial order and that `meet` stays within both sides.

- A seeded simulation in `vapor-sim` (`src/kernel`) drives the kernel's transactions over a store model. The simulated store is the kernel's own in-memory tables, with the executor's request rows, the arrival path of each entry, fuel, and a lock per mission beside them; a crash drops the daemon's memory, and recovery reads those tables again. Crash recovery through a written and re-read store is shown only when the store slice lands. Its scheduler interleaves every transaction with every other. Its executor fails, hangs past its deadline, answers twice, answers for a key it does not hold, or cannot tell; wrappers lose their connection; the calendar moves apart from awake time, both ways; and the daemon crashes before and after each kind of transaction, then recovers from the stored rows alone.
- After every transaction it checks the invariants above and these: each effect is carried out at most once and only after its row is written, a failed row's request can no longer be taken, an unknown start leaves its child starting until it is observed, a child runs as one process at a time, every running process has a row, at most one start of a name is in flight (planned, or started and not yet reported), supervision timers run on awake time, no entry about a child is dropped at the end, root holds entries only about children handed to it, only the person's path answers for the person, issuers reload from their stored arrival path, fuel never goes below zero, a commit writes only over the rows its step read, after three stale commits a step taken under the mission's lock commits, a control entry is stepped before any normal one, every routed `needs_you` report becomes an entry of its own, a move writes no `child.left` or `child.joined` itself and succeeds only from the parent it names, and a question its handlers were asked and did not answer passes to you. At rest: every effect is settled, a mission that is not kept and has nothing left has ended, and a session that exited is shown running only under the move limit above.
- An ended mission's open questions are withdrawn, with one exemption the check names: an outcome question opened after the end, which must be yours and offer no retry.
- Three checks restate the code rather than the design, and so cannot catch a mistake the code and the check share: the restart window and limit (`RestartBound`), the refusal while an effect is unknown (`UnknownPendingRefused`, which calls the kernel's own test), and the table checks the crate's own tests use.
- Twenty-three rules, each turned off alone in a kernel variant, make a pinned seed of the simulation fail a named invariant: fourteen in the timed run and nine more in the release run. The same seed gives the same trace, byte for byte, and `specs/validate_trace.py` checks the traces action by action, as far as a trace shows them, against a restatement of the mission models in Python (TLC does not run on the traces).
- The timed test run uses five crash seeds that between them crash at every crash point, and one seed per timed rule. The release run, after the timed one, checks thousands of seeds, a crash at every boundary of three whole runs, every pinned rule, every other rule turned off over 300 seeds, and the traces.
- Not yet reached by any simulated seed, so caught only by the kernel's scenarios: the prompt rules (`PromptIsASubject`, `PromptBlocksContinue`), `LogicalChild`, `NoRestartOnUnknown`, `ReportFence` (no wrapper of an older generation reports late), `DecideGrant` (every simulated mission holds the grant its handlers use), `MoveFailsPlanned` (masked by the executor's own re-check), and `HeldGrants` and `RecheckOnApply` (no self-change is simulated).

Not simulated: a real store or executor, the daemon's loop, the rule interpreter, programs, and managers (a fixed handler stands in for all three), and imports beyond the revision raise they make. Admission is not sealed: any crate can call `Admission::for_admitting_code` and make the person's issuer. When it is sealed, the test that shows this becomes a compile-fail test, and the seal leaves a test path the simulation can use on every run.
