# Triggers

A trigger runs actions when an event it listens for is recorded in [the event log](events.md). `vapord` follows the log from a stored position, decides each new event against every trigger, and records each firing before its actions run, so a firing happens once even when the daemon stops and starts again.

A trigger on a session ending fires when the session that `vapor claude`, `vapor codex`, or `vapor agy` wraps ends. This one records a `user.session-failed` event, which other triggers can match, each time a session exits with an error:

```console
$ vapor trigger add on-failure --on session.ended --match '{"exit_code": [{"anything-but": 0}]}' --emit session-failed
{"id":"t-5f1c0a2b9e3d4471","name":"on-failure","owner":"user","enabled":true,"revision":1,...}
$ vapor claude
$ vapor event ls --type session.ended
     431  2026-12-08T10:14:40.209Z  session.ended               session/7f2c9a               internal
$ vapor trigger firings on-failure
{"firings":[{"id":"t-5f1c0a2b9e3d4471:event/431","key":"event/431","state":"done","count":1,...}]}
$ vapor event ls --type user.
     433  2026-12-08T10:14:40.236Z  user.session-failed         trigger/t-5f1c0a2b9e3d4471   internal
```

The wrapper reports the session's start, activity, title, harness switches, limits, and end to `vapord` with a token the daemon gave it for that session, so those events are `internal`. When the store cannot record a session's ending after the wrapper's tries, that ending is not in the log, no trigger fires on it, and `/v2/meta` counts it in `log.lost`. A wrapper from a release before this one, or one that cannot read the local token, reports through `POST /v1/events/emit`, and a trigger ignores those `legacy` events unless it asks for them (see [the event log](events.md#tokens)).

## What a trigger holds

`vapor trigger add --file` takes the same definition the routes do:

```json
{
  "name": "on-end",
  "on": [
    {"id": "done", "event": "user.build-finished", "match": {"data": {"kind": ["build"]}}}
  ],
  "overlap": "coalesce",
  "do": [
    {"emit": "session-finished", "data": {"kind": "build"}},
    {"notify": "A session ended"}
  ]
}
```

- `name` is 1 to 64 lowercase letters, digits, `-`, `_`, or `.`, starting with a letter or digit, and is unique on the host. Commands take the name or the id the daemon gives the trigger.
- `on` lists sources. Each names an event type, or every type under a family with `.*` (`harness.*`). A type the registry does not know is refused when the trigger is written; a former name of a type is read as the current one. Any well-formed `user.<name>` type is accepted, since that family is open. `id` names the source in firings and defaults to the type.
- `match` narrows a source. `subject`, `source`, `session`, `mission`, `harness`, and `project` each take a list of accepted values. `trust` takes a list of trust marks. `data` takes a pattern over the event's `data`: each key names a field, a list matches when any item does, a nested object needs every key to match, and an item may be an operator: `prefix`, `suffix`, `glob`, `exists`, `numeric` (as in `[">", 0, "<=", 5]`), or `anything-but`.
- `overlap` says what happens when the trigger matches while one of its firings is unfinished: `starting` (recorded, waiting to run) or `running` (its command runs), or while a session it started runs. Only a trigger with a `run` or `start` action has such firings when an event is decided: `emit` and `notify` finish in the pass that records them, so for a trigger without `run` or `start` every matching event fires. See [overlap](#overlap) for what each policy does.
- `do` lists actions, run in order, and a failed action stops the ones after it. `emit` records a `user.<name>` event (`"emit": "deploy-done"` and `"emit": "user.deploy-done"` both record `user.deploy-done`) with the optional `data` as its data, which other triggers can match with `"event": "user.deploy-done"`. The event's source is `trigger/<id>`, and its cause is the firing's `trigger.fired` event. `notify` records the title on the firing. `run` runs a command in the plugin sandbox (see [running a command](#running-a-command)). `start` starts a session (see [starting a session](#starting-a-session)). `deliver` names surfaces, from `present`, `mac`, `tui`, and `ios`, and writes one delivery of the notification record the event is about to each; a trigger with `deliver` listens only to `notification.*` events. The built-in triggers whose names start with `core.` deliver records this way. You can list, enable, and disable them; no route renames, edits, or removes one, no new trigger takes a `core.` name, and the daemon writes one again at start if it is missing. A trigger of yours that took a `core.` name on an older daemon is kept and never replaced; remove it and the built-in one is written at the next start (see [notifications](notifications.md)).
- `reentrant: true` lets a trigger fire on events its own actions caused.

The owner of a trigger comes from the token that wrote it, never from the definition. Every trigger written through the local token belongs to `user`. At this version only the local token, or the daemon's `--auth-token`, writes, fires, or tests a trigger: a wrapper token or a session token is refused with 403 and the reason. A trigger with a `run` or `start` action acts with your authority each time it fires, so it is created, updated (including a change that adds such an action), enabled, and fired only by the person, and that check stands on its own, so it holds when later versions let other tokens write triggers. Disabling and removing one follow the owner rule below, as for any trigger. The person changes and removes any trigger; a trigger another writer owns changes only through that writer or the person, and a built-in trigger is disabled, never removed.

These parts are refused with a message saying they are not built yet: the `wake`, `call`, `send`, and `answer` actions, schedule, check, and webhook sources, and the `mission`, `when`, `flow`, `catch_up`, `expires`, `fires_left`, and `include_payload` keys, and the `queue`, `replace`, and `steer` overlap policies.

## Running a command

A `run` action runs a program with the event that fired the trigger on standard input:

```json
{
  "name": "on-end-log",
  "on": [{"event": "session.ended"}],
  "do": [{"run": ["./log-ending.sh", "--short"], "timeout_secs": 30}]
}
```

- `run` is the program and its arguments, as a list. There is no shell: the arguments reach the program as written. A program named with a `/` and no leading `/` (`./log-ending.sh`) is taken from the trigger's folder, and a bare name is looked up on `PATH`, which is `/usr/bin:/bin`. The program's name does not begin with `-`: name such a program in the folder as `./-name`.
- The trigger's folder is `triggers/<name>` beside `vapor.db`, by default `~/.local/share/vapor/triggers/<name>`. `vapor trigger show` and `ls` print it as `folder`, and each command as a list in `runs`. The daemon makes `triggers/` and the folder the first time the command runs, readable and writable only by you (mode 0700). A folder you make yourself keeps the mode you give it: other users may read it if you choose, but neither it nor `triggers/` may be writable by group or others. When `triggers/` or the folder is a link, a file, belongs to another user, or can be written by group or others, the command does not run and its firing fails with the reason, which for the last case says to run `chmod go-w` on it. Put the program there. Removing a trigger leaves its folder and the `data` folder in it in place, and a trigger later given the same name uses them; delete the folder yourself when you want what is in it gone.
- Standard input holds the event as `GET /v2/events` serves it, on one line, or `null` for a firing by hand. Treat it as untrusted input: an event can carry text an agent influenced, such as a session's title, and a trigger that asks for `legacy` events gets events any local program could send. Parse it as JSON and never run or evaluate any part of it. The environment holds `PATH`, `VAPOR_TRIGGER`, `VAPOR_TRIGGER_NAME`, `VAPOR_FIRING` (the firing's id, which is the same however often the action is tried, so a command can use it to do its work once), `VAPOR_FIRING_COUNT`, `VAPOR_EVENT_SEQ`, and `VAPOR_LAST_EVENT_SEQ`, and nothing else: no token, and none of the daemon's or a harness's variables.
- `timeout_secs` is 1 to 600 and defaults to 60. A command running at its timeout is sent `SIGTERM` and then `SIGKILL`, with every process in its group, and its firing fails. Within its timeout a command has no limit on CPU or memory, and the `data` folder has no limit on disk space.
- The firing keeps the first 2,048 bytes of standard output and of standard error, with a line saying how many more bytes were not kept, the exit status, and how long it ran. `vapor trigger firings` shows them, with control characters removed. A command's output never goes into an event. Reading firings, like every other read of the daemon, needs no token: any program you run, and on a TCP port bound to loopback any user of the machine, can read what a command printed. Never print a secret.
- Exit status 0 lets the next action run. Any other status, a signal, a timeout, or a command that cannot start fails the firing and stops the actions after it. The end of each command is recorded as `trigger.action.finished` or `trigger.action.failed`, with its outcome and exit status, so another trigger can act on a failure.

Each time the trigger fires, the command runs with the sandbox's permissions and none of yours, as a sandboxed plugin does. `vapor-plugin-host --native-helper private-data` enters the sandbox before it starts the program:

| Platform | What the sandbox enforces |
| --- | --- |
| macOS | A `sandbox-exec` profile that denies by default. The command reads files in the trigger's folder, `/System`, `/usr/lib`, `/usr/bin`, and `/bin`, plus `/dev/null` and `/dev/urandom`, and writes only the folder's `data` folder and `/dev/null`. It can look up the metadata of any path, so it can learn whether any file or folder exists and its type, owner, size, and times, though it cannot read or list what is outside those folders, and it can read system information through `sysctl`. It has no network and cannot fork, so it cannot start a second process: a shell script can use the shell's built-in commands only. The program itself can be any program under those folders, interpreters such as `/usr/bin/perl` and `/usr/bin/osascript` included, and runs with the same limits |
| Linux | Landlock (ABI 3 or later) limits reading to the trigger's folder, `/usr/bin`, `/bin`, `/lib`, `/lib64`, `/usr/lib`, `/usr/lib64`, `/usr/share/locale`, `/usr/share/zoneinfo`, `/etc/ld.so.cache`, `/dev/null`, and `/dev/urandom`, and writing to the folder's `data` folder and `/dev/null`. Landlock ABI 3 does not limit `stat`, so the command can look up the metadata of any path (whether it exists, and its type, owner, size, and times), though it cannot read or list what is outside those folders, and `uname` and `sysinfo` are allowed. A seccomp filter allows a fixed list of system calls with no sockets, no `fork` or `clone`, and no signals to other processes, so the command has no network and cannot start another process: a shell script can use the shell's built-in commands only, though the program itself can be any program in those folders, interpreters included. Descriptors past the three pipes are closed |

On both platforms the `data` folder can hold programs: a command can write one there and run it in place of itself, inside the same sandbox.

When the sandbox cannot be entered (Linux without Landlock ABI 3, or another platform), the helper refuses to start the program and the firing fails with the reason. A command never runs unsandboxed.

The sandbox gives the command no network, so it cannot call the daemon. Were it to record something through another route, that event would start a new chain with no cause, counted afresh against the limit of 256 firings per event.

At most 4 commands run at once on a host, across every trigger. A firing waiting for its turn stays `starting`, and firings start in the order they were recorded, each as its trigger's overlap policy allows.

### When the daemon stops

A command whose daemon stops while it runs cannot be asked whether it finished. When the daemon shuts down, it stops each running command as above, within 2 seconds, and fails its firing with the reason; the actions after it do not run. A shutdown that comes between two actions starts no further command: the firing waits, and resumes at the next action when the daemon starts again. When the daemon crashed instead, the next start finds the firing left `running` and marks it `unknown`, records a `trigger.action.failed` event with the outcome `unknown`, and runs neither the command nor the actions after it again. When the daemon could not record a firing's progress (its database refused the write), the firing waits and is tried again, 5 attempts in all: the waits after the first 4 failures are 1, 2, 4, and 8 seconds. A command in flight at a retry is settled as above, with a reason that names the kind of failure. When the 5th attempt fails, the firing is settled at once, so its trigger is not held: `unknown` when a command was in flight, since its end could not be recorded, with a `trigger.action.failed` event with the outcome `unknown`, and `failed` when no command was in flight. Either reason names the kind of failure, and a change to the trigger meanwhile leaves an `unknown` firing `unknown`. If even that cannot be written, the daemon tries again every 60 seconds.

`"safe_to_repeat": true` on a `run` action says that command may run again in those cases. The firing goes back to `starting` and resumes at that command, with the same `VAPOR_FIRING`: the actions before it, which finished, keep their results and do not run again, and the command runs again from its start. So the command may run more than once for one firing, the earlier runs stopped partway. Mark a command safe only when that does no harm, for instance when it does its work once per `VAPOR_FIRING`. A safe command is interrupted at most 4 times. When the 4th interruption is a crash, the next start marks the firing `unknown`; when it is a shutdown, the daemon stopped the command itself, so the firing is marked `failed` with that reason. Either way the command does not run a fifth time, so a daemon that keeps crashing or restarting never runs it without end. Without the mark, a command runs at most once per firing.

## Starting a session

A `start` action starts a session through the same path as `vapor dispatch`, with a prompt and a project folder the definition holds:

```json
{
  "name": "fix-on-failure",
  "on": [{"event": "session.ended", "match": {"data": {"exit_code": [{"anything-but": 0}]}}}],
  "do": [{"start": {"prompt": "Read the failing test's output and fix the cause.", "project": "/work/app", "provider": "codex"}}]
}
```

```console
$ vapor trigger show fix-on-failure
{"id":"t-9a0e...","name":"fix-on-failure",...,"starts":[{"project":"/work/app","provider":"codex","prompt_chars":49}]}
$ vapor trigger firings fix-on-failure
{"firings":[{"id":"t-9a0e...:event/512","state":"done","result":[{"start":"started","session":"trigger-4be1c07d29a3e5f61b08"}],...}]}
```

- `prompt` is the session's first prompt: 1 to 8,192 bytes, not blank, with no control characters but newlines and tabs. It is used as written. It has no placeholders, and `{{` is refused so a later version can add some without changing what a prompt says.
- `project` is the absolute path of the folder the session starts in, written without `.`, `..`, empty parts, or a trailing `/`, at most 1,024 bytes. The daemon checks it once, when the action runs: the folder must exist and no part of the path may be a link. `pwd -P` prints a folder's path without links. A folder that is missing, is a file, or goes through a link fails the firing with a reason naming the path as the definition wrote it, and starts nothing. The session's terminal opens in the folder after that check, so a link put in place of a folder between the check and the launch is not caught.
- `provider` is `claude`, `codex`, or `agy`. Without it, routing picks the provider as it does for `vapor dispatch`. Your routing rules, and a routing plugin when one is active, apply as they do there, so a rule can send the session to another folder. `harness` and `model` are refused as not built yet; routing picks them.
- `safe_to_repeat`, `timeout_secs`, and `include_payload` are refused on `start`: the daemon never starts a firing's session twice, and an event's content never reaches the prompt.
- A trigger holds at most one `start` action, and a trigger with one cannot be `reentrant`.
- `show` and `ls` list each start's folder, provider (`routing` when the definition names none), and prompt length in `starts`. The prompt is in the definition printed beside it.

The session needs Rex, as `vapor dispatch` does. When the daemon cannot reach Rex before it writes the session's record, the firing fails with the reason and starts nothing.

### What a started session may do

A started session runs with nobody at its terminal, as `vapor dispatch` runs one, and acts with your authority:

- Its client runs with the approval settings you gave it for the harness routing picks. Vapor adds no permission flags, so a client you set to approve its own tool calls does so here too.
- The wrapper answers yes to the client's launch question about trusting the session's own folder, and types a turn again when it ended in a transient API failure. A client you type into turns both off, and nobody types into a started session. `VAPOR_AUTO_APPROVE=0` and `VAPOR_AUTO_CONTINUE=0` in the environment Rex gives its panes turn them off for every wrapped session.
- The client remembers that answer after the session ends. Trusting a folder turns on the folder's own settings for the client, such as a project's hooks, allow rules, MCP servers, or approval mode, and these then run with nobody watching.
- When the client asks permission to run a command, edit a file, or fetch a page, the wrapper handles the request by your approvals mode, as in any wrapped session. Under `auto`, the default, a judge on another of your harnesses decides, and the wrapper allows the request once when the judge approves it; nobody watches a started session, so the judge's verdict is the only check. A request on the fixed floor is never judged. Set `review` or `off` in `~/.config/vapor/approvals.json`, or `VAPOR_APPROVALS` in the environment Rex gives its panes, to have every request wait for you.
- A request the wrapper leaves to you waits on screen, and its session keeps its trigger busy until you answer it or end it.

Read a definition's prompt and folder before you add it. Point it only at a folder whose files and client settings you trust, since the session trusts them for you.

### The prompt and the event

An event can carry text an agent or another program influenced, such as a session's title, and a started session acts with your authority. So nothing from the event that fired the trigger is ever placed in the prompt: the session gets the definition's text, whatever the event says. The session's record names the trigger, the firing, and the action, and no part of the event.

The prompt is kept where `vapor dispatch` keeps one: in the definition and in the session's record. No event, firing result, reason, or log line holds it: the `trigger.action.finished` or `trigger.action.failed` event of a start holds the session's id and the outcome (`started`, `failed`, or `unknown`). Reading a definition, like every read of the daemon, needs no token, so any program you run, and on a TCP port bound to loopback any user of the machine, can read the prompt. Never put a secret in one.

### Once per firing

Each start writes its session's record before Rex opens the session's pane. The record's id (`trigger-` and 20 hex digits) derives from the host, the firing, and the log position of the firing's `trigger.fired` event, which the log never hands out twice. The daemon writes the record, the events of the actions before it, and the firing's note of the session in one transaction, which a record already holding that id refuses. So a firing's start starts at most one session, however often the daemon stops and starts, and no other firing names the same record: a firing by hand with an `--id` used before retention removed its first firing, or a trigger added again under an old name, starts its own session.

A start fails only when the daemon knows it launched nothing: the folder check, routing, or Rex refused before the record was written. Once the record is written, a launch Rex does not acknowledge may have opened a pane, so the start is `unknown`, as a command whose end was lost is: the firing says so with the reason, its `trigger.action.failed` event has the outcome `unknown`, the actions after it do not run, and it is never started again. The daemon's log has Rex's words.

When the daemon stops during a start, the next start settles the firing from what `vapor.db` holds, and never starts a second session:

| What the store holds | What happens |
| --- | --- |
| No record for the firing's start | The daemon starts the session |
| A record whose pane Rex reported open, or whose session reported itself, or no record because you removed it | The start counts as `started`, and the actions after it run |
| A record whose pane was never reported open | The start is `unknown`, and the actions after it do not run |
| A record that names another firing | The firing fails with the reason, starts nothing, and reports nothing of that record |

A firing that ends for another reason while its start's record is written, because its trigger changed or its store work kept failing, is settled the same way from the record.

### The launch deadline

A record whose session has not attached two minutes after it was written, the time a Mission's launch is given, is marked failed with that reason, and stops holding its trigger. The two minutes count from when the daemon started, when that is later, so a daemon that was down does not fail a record whose wrapper is attaching as it starts. Until then the record counts as running, whether the start was `started` or `unknown`. If its session attaches later, the record shows it working again, and it holds its trigger and its place among the 4 again while it runs. Such a session runs beside whatever its trigger started meanwhile, so a late session can take its trigger past its overlap policy and the host past 4.

### Events from a started session

A session a trigger started reports its start, activity, title, and end like any other. The trigger that started it never fires on an event about it for as long as the record's row exists, removed from the session list or not, whatever the event's trust or cause. The evaluator reads the trigger from that row when it decides, and finds the row by the session's id from a report the wrapper sends after the record was removed. Once the row itself is gone, nothing links such a report to the trigger. Other triggers fire on those events as usual.

An event about the session that nothing else caused, such as a wrapper's report, names the firing's `trigger.fired` event as its `cause` and is one level deeper; the change to the session's record that a report brings names the report and is one level deeper again. This link is what counts the session's events toward the 256 firings caused by the event that fired it, and toward the depth limit of 16, for the other triggers that fire on them. Only the stored record gives the link: an event's own content, or one sent through `POST /v1/events/emit`, never does. The link is lost, and those events count afresh, when the store is too busy for the daemon to read the record within 50 ms, when the record was removed, and once the log drops the `trigger.fired` event, after 30 days at most and sooner once it holds 250,000 events.

### How many sessions

- At most 4 sessions that triggers started run at once on a host, across every trigger. A firing that would start another waits `starting` until one ends, and firings start in the order they were recorded.
- A trigger holds one `start` at most, so a firing starts one session at most.
- A trigger that starts a session records at most 12 firings in any hour, counting failed ones and not suppressed ones. The next event it matches is recorded as one `suppressed` firing with the reason, and later events that hour fold into it, raising its count. A firing by hand past the bound answers with its own firing, `suppressed`, and the reason. The trigger fires again once an hour has passed since the earliest of the 12.
- A trigger that starts a session cannot be `reentrant`.
- These bounds are per trigger. Triggers that start sessions fire on each other's sessions, so N of them can start up to 12 times N sessions an hour on a host, 4 at a time: four triggers on any `session.ended` start 48 in an hour before the bound suppresses the rest. A start trigger on a harness event is not linked to the session that caused that event, so it can keep itself going at 12 an hour.

A session a trigger started keeps its trigger busy for [overlap](#overlap) as an unfinished firing would, from when its record is written until it ends: its client exits, its pane closes, the daemon finds its wrapper's process gone, or its launch deadline passes. A session you keep open, or one waiting for you at a prompt, holds its trigger that whole time. A record removed from the session list frees the trigger, and a daemon that starts again counts the sessions from the records it loads.

To free a trigger from a session that will not end, end the session in its pane: answer its prompt and exit the client, or close the pane in Rex. A session whose pane never opened frees its trigger at the launch deadline. Stopping a session interrupts its work and leaves it running, and closing one is refused while it is launching or working.

## Overlap

`overlap` applies while a firing of a trigger with a `run` or `start` action is `starting` or `running`, and while a session the trigger started runs:

| Policy | A matching event while a firing is unfinished | Commands or sessions at once |
| --- | --- | --- |
| `coalesce` (default) | Folds into the firing that has not started its command or session, raising its count and its last event; when every unfinished firing has started, it becomes that waiting firing. So at most one firing waits, and it runs once when the running one ends, with `VAPOR_FIRING_COUNT` saying how many events it stands for, the first of them on standard input, and `VAPOR_EVENT_SEQ` and `VAPOR_LAST_EVENT_SEQ` giving the log positions of the first and the last | 1 |
| `skip` | Recorded as a suppressed firing with the reason, and nothing runs for it | 1 |
| `parallel` with `"parallel": N` | Fires while fewer than N are unfinished; past that, folds as `coalesce` does | N |

A folded event is recorded in the transaction that moves the evaluator's position, so every event that matches leaves a record. The evaluator decides each event against the firings the store holds and the ones it recorded for earlier events of the same pass. A firing counts as unfinished from when it is recorded, whether it waits or its command runs, so how the log is split into pages does not change what fires. A command starts whenever a slot frees, which can be in the middle of a pass, so whether a command has ended before a later event is decided depends on time. A firing by hand is never folded or suppressed: it waits for its turn like any other. A command that hangs is stopped at its timeout.

## When a trigger fires

- A trigger matches only events recorded after it was created or last enabled. A disabled trigger matches nothing.
- Events that reached the log through `POST /v1/events/emit` carry the trust mark `legacy`, because any local program can send one. No trigger fires on a `legacy` event unless its source names `legacy` in `match.trust`. What a firing records carries the trust of the event that caused it. A session ending that the wrapper reported and then, after a lost answer, also sent through v1 is in the log twice, once `internal` and once `legacy`; only a trigger that names `legacy` fires on the second.
- A trigger does not fire on an event that one of its own firings caused, directly or through other triggers, unless it is `reentrant`. A chain of firings deeper than 16 is suppressed.
- One event causes at most 256 firings, counting every firing it caused through other triggers' `emit` actions. The next one is recorded as suppressed with the reason, and later ones are not recorded. The count goes by the earliest event of the chain the log still holds: when retention removes that event mid-chain, each remaining branch counts afresh from a later event, and removing a trigger, or retention removing old firings, takes those firings out of the count. Fan-out stays bounded by the depth limit either way.
- Each firing has a key: `event/<seq>` for the event that fired it, or `manual/<id>` for a firing by hand. A trigger records at most one firing per key, and each action's event carries the firing's id and the action's position, so it is recorded at most once.
- Finished firings (`done`, `suppressed`, `failed`, or `unknown`) are kept for 30 days, and past 1,000 for one trigger the older ones go once they are an hour old. A firing of an event goes only after the daemon has decided every event up to it, so no event fires twice. A firing by hand goes only by age: its `--id` answers with the firing for 30 days, and after that the same id fires again. Stored trigger commands are kept 30 days on the same terms. Retention runs with the event log's, every hour, in transactions of at most 200 rows, and stops between them when the daemon shuts down.

The daemon records a firing, its `trigger.fired` or `trigger.suppressed` event, and its stored position in the log in one transaction, then runs the actions and marks the firing `done`. If the daemon stops between the two, it runs the actions of every firing left `starting` when it next starts. A firing whose trigger changed in between is marked `failed` and runs nothing; one whose trigger changed while its command ran keeps the command's result and its `trigger.action.*` event, and runs none of the actions after it.

A firing is `starting`, `running`, `done`, `suppressed`, `failed`, or `unknown`. An `emit` or `notify` before a command is recorded when the command starts.

The daemon evaluates triggers after it records an event and never while a session's change is being published, so a slow store or a long list of triggers does not hold up sessions. It ends a transaction once it holds 32 or more firings, and only between events, so the firings of one event are recorded in one transaction however many triggers match it, up to one per trigger. A pass stops between transactions when the daemon shuts down, and the next start goes on from the stored position. When a pass fails, the daemon tries again after 1 second, doubling the wait up to 1 minute, and sooner when a new event arrives. A firing whose stored definition this build cannot read is marked `failed`, and the other triggers go on.

Events that retention removed before the daemon decided them are not evaluated. The daemon logs the gap and counts the events in `skipped_events`, served with `GET /v2/triggers`. `update` changes a trigger's definition but not the position it matches from; `enable` on a disabled trigger moves that position to the end of the log, and on an enabled one keeps it.

## Commands

| Command | Does |
| --- | --- |
| `vapor trigger add <name> --on <type> (--emit <name> \| --notify <title>)...` | Writes a trigger with one source. Also takes `--match <json>` and `--disabled`. `--file <definition.json>` writes any definition, with trust marks, emit data, the overlap policy, `reentrant`, and `run` and `start` actions. It asks nothing, so read a definition before you add one that runs a command or starts a session |
| `vapor trigger ls`, `show <trigger>` | Lists triggers, or prints one with its definition and revision; a trigger that runs a command also shows `runs` and `folder`, and one that starts a session shows `starts` |
| `vapor trigger enable <trigger>`, `disable <trigger>`, `rm <trigger>` | Changes or removes a trigger. Removing it removes its firings |
| `vapor trigger fire <trigger> [--id <id>]` | Fires by hand. The same `--id` fires once however often it is sent, and a repeat finishes a firing an earlier attempt left `starting`. A trigger that runs a command or starts a session answers with its firing `starting`, and its command or start runs once the evaluator picks it up; past a start trigger's hourly bound it answers with the firing `suppressed` and the reason |
| `vapor trigger test <trigger> --event <seq>` | Shows what a recorded event would do to the trigger as if it were enabled and created before the event, with no firing in progress. Records and runs nothing |
| `vapor trigger firings <trigger> [--limit <n>]` | Lists recent firings, newest first |

Each command prints the daemon's answer as JSON, with every control character but newlines and tabs removed. The CLI sends writes only to the configured local address, a loopback port or a Unix socket (see [tokens](events.md#tokens) for what that does and does not protect). When `VAPOR_SESSION_TOKEN` is set it sends that token and never reads the local token, which the daemon refuses for trigger writes at this version. Otherwise it uses `VAPOR_AUTH_TOKEN` when set, for a daemon started with `--auth-token`, and else the local token the daemon writes to `~/.local/share/vapor/local-token` at each start. It never sends a cloud token, and refuses a write when `VAPOR_DAEMON_URL` names another host. A daemon run with a non-default state path keeps its token elsewhere, so the CLI's writes to it are refused with 401 unless `VAPOR_AUTH_TOKEN` is set. `--match` and `--file` must hold one JSON object each.

When a trigger listens for a registered type this daemon does not record yet, the write succeeds and its answer lists a warning in `warnings`. Such a trigger does not fire until a later version records the type.

## Routes

| Route | Purpose |
| --- | --- |
| `GET /v2/triggers` | Every trigger |
| `POST /v2/triggers/commands` | `{"request_id", "command", "trigger", "expected_revision", "definition", "enabled"}`, where `command` is `create`, `update`, `enable`, `disable`, or `remove`. `create` takes `definition` and `enabled`, `update` takes `trigger`, `definition`, and `expected_revision`, and the others take `trigger` and `expected_revision`; any other key is refused. A repeated `request_id` returns the first answer to the writer that sent it first and is refused with 409 for any other. A stale `expected_revision` is refused with 409 |
| `GET /v2/triggers/{trigger}` | One trigger |
| `POST /v2/triggers/{trigger}/fire` | `{"request_id"}`: fires by hand and returns the firing |
| `POST /v2/triggers/{trigger}/test` | `{"event": seq}`: the outcome, with nothing recorded |
| `GET /v2/triggers/{trigger}/firings?limit=N` | Recent firings, 1 to 500 |

The routes follow the rules for [requests from web pages](events.md#requests-from-web-pages): a request with an `Origin` header, a cross-site `Sec-Fetch-Site`, or a `Host` other than the daemon's loopback address is refused, and a write needs JSON and the local token. A client learns that a daemon serves triggers from the `triggers` feature in `/v2/meta`.

## Limits

| Limit | Value |
| --- | --- |
| Request body | 64 KiB, refused with 413 |
| Definition | 16 KiB of compact JSON |
| Triggers on one host | 1000 |
| Sources, actions | 8 each |
| Pattern list items, `anything-but` lists included | 256 in all |
| Pattern string, `prefix`, `suffix`, and `glob` values included | 256 bytes |
| `emit` data | 4096 bytes of JSON |
| `notify` title | 200 characters |
| `run` arguments | 1 to 32, each at most 1024 bytes with no control characters, 4096 bytes in all |
| `run` timeout | 1 to 600 seconds, 60 when not given |
| Output kept per command | 2,048 bytes of standard output and of standard error |
| Commands running at once | 4 on a host |
| `start` prompt | 1 to 8,192 bytes with no control characters but newlines and tabs |
| `start` project | An absolute path of at most 1,024 bytes |
| Sessions started by triggers running at once | 4 on a host |
| `start` actions in a trigger | 1 |
| Firings of a trigger that starts a session | 12 in any hour, not counting suppressed ones |
| A started session's launch | 2 minutes to attach |
| Chain depth | 16 |
| Firings caused by one event | 256 |

A write past a limit is refused with a message naming it. `GET /v2/triggers` returns every trigger, at most 1,000, in one answer, and the firings route returns the newest 500 at most; neither is paged at this version.

The events triggers record hold ids, counts, names, and the data written in the trigger, and never a `start` prompt, other prompt text, or anything a session said. Firings hold the same, plus what a command printed, up to the limits above. A command can print text from its event, such as a session's title, so a firing's kept output can hold it; that output never goes into an event.
