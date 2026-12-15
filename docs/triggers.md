# Run a trigger when a host records an event

Suppose you want to count answers to questions. A rule that fires when someone sees a question will count a decision too early. Match `notification.answered` in the [event log](events.md) and test it against an acknowledgement before you enable the rule.

## Test a trigger before enabling it

Open a terminal on a test host outside a Vapor session. The host requires [your own credential](#who-can-authorize-a-trigger) to create, test, and remove a rule.

Complete [the question exercise](notifications.md#try-a-question-you-can-answer-yourself), or find an acknowledgement and an answer on the same host. Use `vapor trigger ls` to check that `answer-log` is free.

```sh
vapor event ls --type notification.
vapor trigger ls
vapor trigger add answer-log --on notification.answered --emit answer-seen --disabled
```

The new trigger is disabled. Use the positions of the two events in your log. In this example the acknowledgement is at 7 and the answer is at 9.

```sh
vapor trigger test answer-log --event 7
vapor trigger test answer-log --event 9
vapor trigger firings answer-log
```

| Command | Expected result | How to interpret it |
| --- | --- | --- |
| Test position 7 | `"outcome":"no_match"` | Someone saw the question. |
| Test position 9 | `"outcome":"fire"` | The answer matches the rule. |
| List firings | `{"firings":[]}` | Neither test ran an action. |

A test evaluates a recorded event as if the rule had been enabled before the event and had no unfinished firings. It doesn’t replay a command or start a session.

## Watch a new answer

If you enable this rule it will record `user.answer-seen` for **every** matching answer on this host. Check that no other rule acts on that event before continuing.

```sh
vapor trigger enable answer-log
```

Ask and answer a new question on the same host. Enabling the rule starts it at the end of the log, so the earlier answer at position 9 has no effect.

```sh
vapor trigger firings answer-log
vapor event ls --type user.answer-seen
```

In the example run, the answer arrived at 16. The firing had `"key":"event/16"` and the new event appeared at 19. A firing names the event that caused it. A later log position tells you where the action’s result landed. Other events can arrive between the two.

To remove this exercise and its firing history, run `vapor trigger rm answer-log`. To keep the history and stop new firings, use `vapor trigger disable answer-log`.

For a recurring visit to a project, use [a Mission](missions.md) with `--every SECONDS`. Triggers listen for recorded events. They don’t run on a timer.

## Match a session exit

To record a failure when a wrapped client exits with a nonzero status, try this rule on a host with a recorded `session.ended` event. Choose a new rule name if `on-failure` is taken.

```sh
vapor trigger add on-failure --on session.ended \
  --match '{"exit_code":[{"anything-but":0}]}' --emit session-failed --disabled
vapor event ls --type session.ended
```

Inspect an exit with `vapor event show SEQ`, then run `vapor trigger test on-failure --event SEQ` with that position. Check both a zero and a nonzero exit before enabling the rule. An exit status describes the client process. A client can finish with status zero after a failed test inside the session.

The wrapper reports starts, activity, titles, switches, limits, and exits to the host. Reports accepted through the v2 endpoint carry the `internal` trust mark. A report sent through `POST /v1/events/emit` carries `legacy` and won’t match by default. If the store misses an exit after the wrapper exhausts its retries, no event reaches the trigger. Check `log.lost` in `/v2/meta` and the [reporting rules](events.md#tokens).

## What a trigger holds

A trigger has sources (`on`) and ordered actions (`do`). To separate a successful client exit from a failing one, save this definition as `on-end.json` and run `vapor trigger add --file on-end.json --disabled`. You can [test it](#test-a-trigger-before-enabling-it) against a recorded exit without recording a firing.

```json
{
  "name": "on-end",
  "on": [
    {"id": "zero", "event": "session.ended", "match": {"data": {"exit_code": [0]}}}
  ],
  "overlap": "coalesce",
  "do": [
    {"emit": "session-finished", "data": {"exit": "zero"}},
    {"notify": "The client exited with status zero"}
  ]
}
```

- `name` identifies the trigger on this host. Use 1 to 64 lowercase letters, digits, `-`, `_`, or `.`. Start with a letter or digit. Commands take this name or the generated ID.
- Each source names a type, such as `session.ended`, or a family, such as `harness.*`. Its `id` appears in firings and defaults to the type. The host resolves registered aliases and accepts valid `user.<name>` events. Unknown types fail at creation.
- In the example, `match` requires an exit code of zero. For metadata, `subject`, `source`, `session`, `mission`, `harness`, `project`, and `trust` each take a list of acceptable values. For `data`, every specified field must match, including nested fields. A list matches if any item does.
- A pattern can use `prefix`, `suffix`, `glob`, `exists`, `numeric`, or `anything-but`. For example, `{"numeric":[">",0,"<=",5]}` accepts values above zero and up to five.
- [Overlap](#overlap) controls what happens while a command or session keeps the trigger busy. `reentrant: true` lets a trigger react to effects of its own actions. You cannot combine it with `start`.

### Choose an action

The host runs actions in order. A failure prevents later actions from running.

| Action | Effect |
| --- | --- |
| `emit` | Record a `user.` event with optional `data`. Both `session-finished` and `user.session-finished` produce `user.session-finished`. The source is `trigger/<id>` and the cause is `trigger.fired` |
| `notify` | Store a title on the firing. Read it with `vapor trigger firings` |
| `run` | [Run a program](#running-a-command) in the plugin sandbox |
| `start` | [Start a session](#starting-a-session) with a fixed prompt through Rex |
| `deliver` | Record delivery of a notification to one or more of `present`, `mac`, `tui`, and `ios`. All sources must be notification events |

[Built-in notification triggers](notifications.md#delivery) use `deliver`. The host reserves `core.` names. If you own a trigger created under one of those names by an older build, it keeps the name. Removing it lets the daemon create the built-in on the next startup.

### Who can authorize a trigger?

The credential determines ownership. The local person's triggers belong to `user`. The daemon accepts trigger writes, tests, and manual firings from that person. A wrapper or session credential gets 403. A user can manage other owners' triggers, subject to the restrictions on built-ins. Otherwise only the owner can change a trigger. The daemon checks the person's authority separately when creating, editing, enabling, or firing a trigger with `run` or `start`.

A saved definition can cause future work without asking again. The host rejects schedule, check, and webhook sources, the actions `wake`, `call`, `send`, and `answer`, and the policies `queue`, `replace`, and `steer`. It also rejects `mission`, `when`, `flow`, `catch_up`, `expires`, `fires_left`, and `include_payload`.

## Running a command

To see whether the action ran twice, print the firing ID. Use a test host with the packaged `vapor-plugin-host` helper. Confirm that `log-answer` is free and that you have no script under that name from an earlier exercise. Save this file as `log-answer.json`.

```json
{
  "name": "log-answer",
  "on": [{"event": "user.answer-seen"}],
  "do": [{"run": ["./record.sh"], "timeout_secs": 30}]
}
```

Add the definition disabled. The following example uses `jq` to find the folder on the host. It stops if `record.sh` exists.

```sh
vapor trigger add --file log-answer.json --disabled
```

```sh
(
  set -eu
  umask 077
  folder=$(vapor trigger show log-answer | jq -er '.folder')
  mkdir -p "$folder"
  set -C
  cat > "$folder/record.sh" <<'SH'
#!/bin/sh
printf 'firing=%s count=%s\n' "$VAPOR_FIRING" "$VAPOR_FIRING_COUNT"
SH
  chmod 700 "$folder/record.sh"
)
```

After creating the script, enable it. While enabled, it will also run on each `user.answer-seen` event, including those from [the first exercise](#watch-a-new-answer).

```sh
vapor trigger enable log-answer
vapor trigger fire log-answer --id smoke-1
vapor trigger fire log-answer --id smoke-1
vapor trigger firings log-answer
```

Look for **one** firing with `"key":"manual/smoke-1"`. A command can be waiting to run when you first list it. Once it reaches `done`, expect an exit code of zero and output like this in `result`.

```text
firing=t-0123456789abcdef:manual/smoke-1 count=1
```

The second request reused the ID. If `answer-log` is enabled, ask and answer a new question. That creates a separate firing with an `event/<seq>` key. Compare the first and last event positions when several answers arrive together.

Use `vapor trigger disable log-answer` to stop future runs. Removing a trigger also removes the firing history, but leaves its folder, including `data`. Inspect that folder before reusing the name.

### What the program receives

`run` holds an argument list. Vapor starts the executable directly. For a relative path with a slash, such as `./record.sh`, it starts in the trigger's folder. Bare names use `PATH=/usr/bin:/bin`. For a filename that starts with a hyphen, write `./-name`.

The command reads one line of JSON on standard input. An automatic firing gets the [event](events.md#what-an-event-holds). A manual firing gets `null`. Treat the input as data. Other programs can supply text, especially if you accept `legacy` events. Never evaluate that text as code.

| Variable | Meaning |
| --- | --- |
| `VAPOR_TRIGGER`, `VAPOR_TRIGGER_NAME` | Trigger ID and name |
| `VAPOR_FIRING` | One ID across retries of this firing |
| `VAPOR_FIRING_COUNT` | Number of events represented by this firing, or 1 for a manual firing |
| `VAPOR_EVENT_SEQ`, `VAPOR_LAST_EVENT_SEQ` | First and last positions, empty for a manual firing |

Vapor supplies those variables and `PATH`. It does not forward daemon or harness credentials.

### Where a command can read and write

The default folder is `~/.local/share/vapor/triggers/<name>` beside `vapor.db`. Find it under `folder` in `show` or `ls`, alongside the argument lists in `runs`. At first use the daemon creates missing trigger directories with mode `0700`. It keeps the mode of directories you supplied. Both the trigger folder and its parent `triggers/` must be directories you own, with no links or write permission for group or others.

The `vapor-plugin-host --native-helper private-data` helper applies the sandbox before launch. Every command can read its trigger folder, `/dev/null`, and `/dev/urandom`. It can write to its `data` subfolder and `/dev/null`. Use shell built-ins in a script. The command cannot launch a second process or open a network connection, including one to the daemon.

| Host | Other readable paths | Enforcement |
| --- | --- | --- |
| macOS | `/System`, `/usr/lib`, `/usr/bin`, `/bin` | A default-deny `sandbox-exec` profile limits file access and process creation |
| Linux | `/usr/bin`, `/bin`, `/lib`, `/lib64`, `/usr/lib`, `/usr/lib64`, `/usr/share/locale`, `/usr/share/zoneinfo`, `/etc/ld.so.cache` | Landlock ABI 3 or later limits file access. A seccomp filter limits system calls and blocks sockets, child processes, and signals to other processes. Only the three standard pipes remain open |

If the sandbox is unavailable the firing fails before the program starts. The restrictions also cover interpreters and a program that replaces itself with code in `data`. They permit filesystem metadata lookups, including existence, owner, size, and timestamps, and some system information through `sysctl` on macOS or `uname` and `sysinfo` on Linux. The timeout sets no CPU, memory, or disk quota.

### Read the result

The host runs at most four commands at once across all triggers. Other firings wait in `starting` in recorded order, subject to [overlap](#overlap).

A zero exit lets the next action run. A launch failure, signal, nonzero exit, or timeout stops the firing. The default timeout is 60 seconds. Look for `trigger.action.finished` or `trigger.action.failed` for the outcome and exit status.

<!-- claim[trigger.output] -->
When a command finishes, even with a nonzero exit, the firing keeps its duration and the first 2,048 bytes of each output stream. A message at the end of each truncated stream counts the omitted bytes.

<!-- claim[trigger.output] -->
The host reserves part of the timeout to send `SIGTERM` and then `SIGKILL` to the process group. On timeout the firing records `timed_out` and the duration. Both output fields are empty, even if the command printed text.

<!-- claim[trigger.output] -->
`vapor trigger firings` filters control characters. A local program that can read the daemon can read this output, including other users on a shared machine with an unauthenticated loopback listener. Keep secrets out of it. The event log omits command output.

### When the daemon stops

By default a command runs at most once per firing. If the daemon cannot prove a command finished, inspect its effects before requesting another run.

| Interruption | What happens by default |
| --- | --- |
| Shutdown between actions | Wait for restart and continue with the next action |
| Shutdown while a command runs | Allow up to two seconds to stop and record it. Mark the firing `failed` and skip the remaining actions |
| Crash with a command in flight | On restart, mark the firing `unknown` and write `trigger.action.failed` with that outcome. Skip the remaining actions |
| Store cannot save progress | Retry the store work up to five attempts in total, waiting 1, 2, 4, then 8 seconds |

After the fifth failed attempt the host tries to settle the firing as `unknown` for an in-flight command or `failed` otherwise. An unknown command also gets a failure event. The reason identifies the failure. Changing the definition cannot turn an uncertain outcome into a success. If the final write also fails, the host retries it every 60 seconds.

Set `"safe_to_repeat": true` on a `run` action only when a partially completed run can safely start over. For example, a program could use `VAPOR_FIRING` as the key for a single stored result. Vapor keeps completed actions and restarts the interrupted command with the same firing ID. Three retries are possible. On the fourth interruption a crash leaves the result `unknown` and an orderly shutdown leaves it `failed`.

## Starting a session

A failing process exit tells you **which session ended**. It leaves out the test output. If you need a fresh diagnosis, a `start` action can ask a new session to run the suite in a specific checkout. The new session gets your fixed prompt, so include what it needs to do the work there.

Save this example as `diagnose-exit.json`. Leave it disabled while reviewing it. The condition matches any nonzero session exit on the host, including exits from other projects. Each matching exit would send work to `/work/app`.

```json
{
  "name": "diagnose-exit",
  "on": [{"event": "session.ended", "match": {"data": {"exit_code": [{"anything-but": 0}]}}}],
  "do": [{
    "start": {
      "prompt": "Run the test suite and report the first failure. Leave files unchanged.",
      "project": "/work/app",
      "provider": "codex"
    }
  }]
}
```

```sh
vapor trigger add --file diagnose-exit.json --disabled
vapor trigger show diagnose-exit | jq '{enabled,starts}'
```

```json
{
  "enabled": false,
  "starts": [{"project": "/work/app", "provider": "codex", "prompt_chars": 71}]
}
```

Narrow the source to the sessions you intend to monitor before using a rule like this. Check the full definition, including the prompt. The `starts` summary in `ls` and `show` gives the length in characters. Validation uses bytes.

| Field | How the host uses it |
| --- | --- |
| `prompt` | Send the text as written. Use 1 to 8,192 bytes with some non-whitespace text. Newlines and tabs are allowed. Other control characters and `{{` are rejected |
| `project` | Use an absolute directory path of at most 1,024 bytes with no empty parts, `.`, `..`, or trailing slash. Run `pwd -P` in the intended folder to see the physical path |
| `provider` | Choose `claude`, `codex`, or `agy`. Omit it to use [dispatch routing](programmable-routing.md). The summary then reports `routing` |

The daemon checks the project when the action runs. A missing folder, a file in its place, or a link anywhere in the path fails the firing. This is one check before launch. The folder can change between check and launch, and a dispatch rule or plugin can change the working directory. Review those rules on the execution host.

Routing chooses the harness and model. The host rejects `harness`, `model`, `safe_to_repeat`, `timeout_secs`, and `include_payload` on this action. Each trigger can have one `start` at most and cannot combine it with `reentrant`. Launch requires Rex.

### What a started session may do

A `start` uses the same permissions as a dispatched session. The command sandbox described above applies to `run` alone. A request to leave files unchanged expresses your intent. The client settings determine what it can actually do.

Before enabling an unattended session, review these settings on the host.

| Decision | What to check |
| --- | --- |
| Client permissions | By default Vapor can request the client's native automatic review mode. Explicit client settings and permission flags matter too. Check the client that routing will start |
| Trust in the launch folder | Vapor can accept the Claude Code or Codex prompt to trust the launch folder. A client can remember that decision and load project hooks, allow rules, MCP servers, and other settings |
| Retrying a turn | The wrapper can ask the client to continue after a transient API error. An unattended launch can proceed without anyone typing |
| Tool permission prompts | With `auto`, the default, Vapor can answer eligible requests. Some requests go to a judge. Requests barred from automatic approval stay with you. Use `review` for a recorded recommendation or `off` to turn off Vapor's reviewer |

Set the review mode in `~/.config/vapor/approvals.json` or through `VAPOR_APPROVALS` in the environment Rex gives its panes. `VAPOR_AUTO_APPROVE=0` disables automatic folder trust and `VAPOR_AUTO_CONTINUE=0` disables automatic continuation there. A manual keystroke also stops those two features for the session. See [session supervision](../README.md#session-supervision).

A prompt that needs you waits on screen. The session holds its place in the [overlap policy](#overlap) until it ends.

### The prompt and the event

A `start` uses no event text or placeholders. Its session record identifies the trigger, firing, and action. It stores the prompt, as does the trigger definition. Keep secrets out of both. Programs with access to the daemon can read the definition, including other users on a shared unauthenticated loopback port.

The firing result and `trigger.action.finished` or `trigger.action.failed` report the outcome (`started`, `failed`, or `unknown`) and a session ID when available. They omit the prompt. A result of `started` tells you the launch reached a pane or the wrapper reported. Check the session for the actual diagnosis.

### Once per firing

To see whether a launch needs your attention, run `vapor trigger firings diagnose-exit`. If Rex didn't acknowledge a launch, it may have opened a pane. Look at the session record and daemon log before asking for more work.

Before opening a pane, Vapor records the session, the firing's reference to it, and the events for preceding actions in one transaction. The session ID starts with `trigger-` and 20 hex digits derived from the host, firing, and log position of `trigger.fired`. A different firing gets its own ID, even if a trigger name or an expired manual key is reused. A record occupying the ID prevents a second launch.

If the daemon stops mid-launch, it uses the stored evidence on restart. The same evidence settles a start interrupted by a definition change or persistent store failure.

| Evidence | Result |
| --- | --- |
| No start record has been written | The pending firing can attempt the launch |
| Rex acknowledged the pane, the session reported, or the record was deliberately removed | Count it as `started` and continue to the next action |
| The record exists but the launch has no acknowledgement | Record `unknown`, write `trigger.action.failed`, and skip later actions. The daemon won't launch the session again |
| The ID belongs to another firing | Fail without launching or revealing the other record |

A failure before the record is written, such as a missing directory or an unreachable Rex server, can establish that nothing launched. That is a `failed` start.

### The launch deadline

The host gives a wrapper two minutes to attach, counted from the later of record creation and daemon startup. An unattached record holds a session slot until that deadline, even when its launch result is `unknown`. At the deadline the host marks it failed and frees the slot.

A late wrapper can bring that record back into use. By then another firing may have taken the slot. This is how a late attachment can temporarily put a trigger over its overlap limit or a host over four sessions.

### Events from a started session

The session reports starts, activity, titles, and exits like other sessions. The originating trigger skips events about its own session while the host can find the stored row. That protection survives removal from the visible list as long as the underlying row remains. Other triggers can act on the same events.

For example, if a firing starts a session, the next three links can be `trigger.fired`, `session.started`, and `session.updated`. Each is one level deeper. The report names the firing as its cause when it has no more specific cause. The record update names the report.

The daemon uses the stored relationship to count events toward the [chain limits](#when-a-trigger-fires). Event text cannot create it. If the lookup exceeds 50 ms, the record is unavailable, or the firing event has aged out of the log, later events can count toward a fresh chain.

### How many sessions

The host admits up to four concurrent sessions across triggers. A fifth waits in `starting`. The host considers waiting firings in recorded order. One firing can start one session.

**The hourly limit belongs to the trigger.** A trigger that starts sessions can record 12 firings in a rolling hour, including failures. The next matching event creates a `suppressed` firing. Subsequent matches during the wait increase its count. Manual requests over the limit receive their own suppressed firing and reason. The oldest counted firing leaves the window after an hour.

Two triggers can react to each other's sessions. Four broad rules could request 48 launches an hour between them. A harness event may have no link to the session that caused it, so even a single broad rule can keep requesting work. Prefer a narrow event and test it against an event you intend to exclude.

A session occupies a place from the time the record is written until the client exits, the pane closes, the host discovers that the wrapper is gone, the launch deadline passes, or the record leaves the list. On restart the host counts the records it loads. To release a session waiting on a prompt, answer it and exit the client or close its Rex pane. Stopping work can leave the session open. Vapor refuses to close a session through its controls while it's launching or working.

## Overlap

Suppose three answers arrive while `log-answer` runs its first command. If the command is busy for all three, the default policy schedules one more run. That run has `VAPOR_FIRING_COUNT=3`. Its input describes the first of those answers. The two position variables let you look up the first and last events.

| Policy | While the trigger is busy | Concurrent commands or sessions per trigger |
| --- | --- | --- |
| `coalesce` (default) | Add the event to a waiting firing and update its last position. If every unfinished firing has begun, create one waiting firing | 1 |
| `skip` | Record a suppressed firing and reason without running an action | 1 |
| `"overlap":"parallel", "parallel":N` | Fire until N are unfinished. Then combine events as for `coalesce` | N, subject to host limits |

A recorded firing counts while `starting` or `running`. A session it launches keeps the trigger busy until it ends. A trigger with only `emit` and `notify` finishes in the evaluation pass, so the next matching event can fire.

The daemon counts earlier matches in the same pass. It records each combined event in the transaction that advances its position. Splitting the same events into different pages doesn't reset the count. A command can finish between events, so timing affects the result.

A manual firing waits its turn. Overlap won't combine it with another or skip it, but the [hourly session limit](#how-many-sessions) applies.

## When a trigger fires

Work through these checks if you expected an action and didn't see it.

1. **Position.** The event must follow creation or the last change from disabled to enabled. Updating a definition or enabling an already enabled trigger preserves its position. Re-enabling a disabled trigger starts at the end of the log.
2. **Type and filter.** A trigger fires at most once per event, even if two sources match. Look for `warnings` when adding a registered type the daemon doesn't emit. Check `vapor event types` on the same host.
3. **Trust.** A source must explicitly include `legacy` in `match.trust` to act on an event sent through `POST /v1/events/emit`. If both an internal report and a legacy copy appear, a default source sees only the internal one. A firing's events inherit the triggering event's trust.
4. **Cause.** Unless `reentrant` is enabled, a trigger skips events it caused, even through another trigger. A session launch has [additional rules](#events-from-a-started-session).
5. **Limits.** Check `vapor trigger firings` for a suppression reason, or a waiting firing whose count rose. A chain beyond depth 16 gets a suppression at the first level past the limit. The evaluator ignores deeper events.
6. **Retention.** If the log discarded events before evaluation, the daemon logs the gap and counts them in `skipped_events` on `GET /v2/triggers`. Re-enabling the rule cannot replay those events.

### How firings are counted

An automatic firing has a key like `event/16`. A manual firing has a key like `manual/smoke-1`. Each trigger keeps one firing per key. The host uses the firing ID and action position to identify the action's event.

A single event can cause up to 256 firings through a chain of triggers. Vapor records one more suppression with the reason, then stops recording further firings for that root. It counts from the earliest retained event in the chain. If that event expires, each surviving branch starts counting from a later event. Deleting a trigger or expiring its firings also removes them from the count.

Finished event firings are eligible for removal after 30 days. When a trigger exceeds 1,000, older entries can go after an hour, once the evaluator has passed their events. Manual IDs and command receipts last 30 days. After retention removes a manual ID, using it again can run the action again. Cleanup runs hourly with event retention in transactions of at most 200 rows.

### What survives a restart

The daemon saves a firing, its `trigger.fired` or `trigger.suppressed` event, and the evaluator position together. A firing can be `starting`, `running`, `done`, `suppressed`, `failed`, or `unknown`. An `emit` or `notify` before a command is recorded when the command starts.

- On restart, a waiting firing can resume. If the definition changed while it waited, the host marks it failed. A stored definition this build cannot read also fails without stopping other triggers.
- If the definition changed while a command ran, the host keeps its result and action event, then skips later actions. See [command interruptions](#when-the-daemon-stops) and [session launches](#once-per-firing) for uncertain outcomes.
- The evaluator works after event publication. It finishes the current event before ending a transaction that reaches 32 firings. It can stop between transactions and resume at the saved position. A failed pass retries after one second, doubling up to a minute, or sooner on a new event.

## Commands

Commands print JSON with control characters other than tabs and newlines removed. Use the trigger's name or ID.

| Command | What it does |
| --- | --- |
| `vapor trigger add <name> --on <type> (--emit <name> \| --notify <title>)...` | Create a single-source rule. Add `--match <json>` to filter event data and `--disabled` to leave it off |
| `vapor trigger add --file <definition.json> --disabled` | Save a full definition. Omitting `--disabled` enables it without asking again |
| `vapor trigger ls`, `show <trigger>` | List triggers or read one definition, revision, and any `runs`, `folder`, or `starts` |
| `vapor trigger enable <trigger>`, `disable <trigger>`, `rm <trigger>` | Enable, disable, or remove a trigger. Removal deletes its firing history |
| `vapor trigger test <trigger> --event <seq>` | Evaluate an earlier event as if the rule were enabled with no pending work. Run and record nothing |
| `vapor trigger fire <trigger> [--id <id>]` | Request an actual firing. Reusing an ID during retention returns the same firing and can finish pending work. A command or launch can return `starting` |
| `vapor trigger firings <trigger> [--limit <n>]` | List recent firings, newest first |

The CLI expects one JSON object for `--match` or `--file`. It sends writes over loopback or a Unix socket and refuses a remote `VAPOR_DAEMON_URL`. If `VAPOR_SESSION_TOKEN` or `VAPOR_SESSION_CREDENTIAL` is set, trigger writes get the session credential and the host refuses them. Use your own terminal outside the session.

Otherwise, the CLI uses `VAPOR_AUTH_TOKEN` for a host running with `--auth-token` if configured, then the default [local token path](events.md#where-local-credentials-apply) if no such credential was configured. A host with a custom state path may keep the token elsewhere, resulting in 401. The CLI never uses cloud credentials here.

## Routes

Look for the `triggers` feature in `GET /v2/meta`. These routes share the [local web request checks](events.md#requests-from-web-pages). Writes require a JSON body and the person's credential.

| Route | Purpose |
| --- | --- |
| `GET /v2/triggers` | All triggers plus the count of skipped events |
| `GET /v2/triggers/{trigger}` | One trigger |
| `GET /v2/triggers/{trigger}/firings?limit=N` | Recent firings with a limit from 1 to 500 |
| `POST /v2/triggers/{trigger}/fire` | Send `{"request_id":"smoke-1"}` to fire by hand |
| `POST /v2/triggers/{trigger}/test` | Send `{"event":9}` to test a recorded event without running the actions |
| `POST /v2/triggers/commands` | Create, update, enable, disable, or remove a trigger |

Send `request_id` and `command` on every request to `/commands`. The other accepted fields depend on the command.

| Command | Additional fields |
| --- | --- |
| `create` | `definition` and optional `enabled`, which defaults to true |
| `update` | `trigger`, `definition`, and optional `expected_revision` |
| `enable`, `disable`, `remove` | `trigger` and optional `expected_revision` |

Unsupported keys fail validation. A stale revision gets HTTP 409. Repeating a request ID returns the saved response to the original writer. Another writer using that ID gets 409.

## Limits

| Limit | Value |
| --- | --- |
| Request body | 64 KiB, refused with 413 |
| Definition | 16 KiB of compact JSON |
| Triggers on one host | 1,000 |
| Sources, actions | 8 each |
| Nested pattern depth | 8 |
| Parallel setting | 1 to 64, subject to the host limits |
| Pattern list items, `anything-but` lists included | 256 in all |
| Pattern string, `prefix`, `suffix`, and `glob` values included | 256 bytes |
| `emit` data | 4,096 bytes of JSON |
| `notify` title | 200 characters |
| `run` arguments | 1 to 32, each at most 1,024 bytes with no control characters, 4,096 bytes in all |
| `run` timeout | 1 to 600 seconds, 60 when not given |
| Output kept per command | Up to 2,048 bytes of standard output and of standard error when the command finishes. None on timeout |
| Commands running at once | 4 on a host |
| `start` prompt | 1 to 8,192 bytes with no control characters but newlines and tabs |
| `start` project | An absolute path of at most 1,024 bytes |
| Concurrent session slots | 4 on a host. [Late attachments](#the-launch-deadline) can exceed this |
| `start` actions in a trigger | 1 |
| Firings of a trigger that starts a session | 12 in any hour, not counting suppressed ones |
| A started session's launch | 2 minutes to attach |
| Chain depth | 16 |
| Firings caused by one event | 256 |

The host names the limit when it rejects a definition. Neither list is paginated. `GET /v2/triggers` returns up to 1,000 triggers. The firings route returns up to 500 recent rows.

<!-- watch[trigger.output,event.content] -->
The event log carries IDs, counts, names, and the `data` you chose for `emit`. The host leaves out the session prompt and command output. Firing results can include text printed by a command, subject to the output limit.
