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
- `overlap` says what happens when the trigger matches while one of its firings is still `starting`, recorded but with its actions not yet run: `coalesce` (the default) folds the new event into that firing and raises its count, `skip` records a suppressed firing, and `parallel` with `"parallel": N` allows up to N at once. A merged event is recorded in the transaction that moves the evaluator's position, so every event that matches leaves a record. At this version a pass finishes what is `starting` before it decides events, `emit` and `notify` finish in the pass that records their firing, and a firing by hand is recorded and finished between passes, so no firing is `starting` when an event is decided and `overlap` does not change what fires.
- `do` lists actions, run in order. `emit` records a `user.<name>` event (`"emit": "deploy-done"` and `"emit": "user.deploy-done"` both record `user.deploy-done`) with the optional `data` as its data, which other triggers can match with `"event": "user.deploy-done"`. The event's source is `trigger/<id>`, and its cause is the firing's `trigger.fired` event. `notify` records the title on the firing.
- `reentrant: true` lets a trigger fire on events its own actions caused.

The owner of a trigger comes from the token that wrote it, never from the definition. Every trigger written through the local token belongs to `user`. At this version only the local token, or the daemon's `--auth-token`, writes, fires, or tests a trigger: a wrapper token or a session token is refused with 403 and the reason. The person changes and removes any trigger; a trigger another writer owns changes only through that writer or the person, and a built-in trigger is disabled, never removed.

These parts are refused with a message saying they are not built yet: the `run`, `start`, `wake`, `call`, `deliver`, `send`, and `answer` actions, schedule, check, and webhook sources, and the `mission`, `when`, `flow`, `catch_up`, `expires`, `fires_left`, and `include_payload` keys.

## When a trigger fires

- A trigger matches only events recorded after it was created or last enabled. A disabled trigger matches nothing.
- Events that reached the log through `POST /v1/events/emit` carry the trust mark `legacy`, because any local program can send one. No trigger fires on a `legacy` event unless its source names `legacy` in `match.trust`. What a firing records carries the trust of the event that caused it. A session ending that the wrapper reported and then, after a lost answer, also sent through v1 is in the log twice, once `internal` and once `legacy`; only a trigger that names `legacy` fires on the second.
- A trigger does not fire on an event that one of its own firings caused, directly or through other triggers, unless it is `reentrant`. A chain of firings deeper than 16 is suppressed.
- One event causes at most 256 firings, counting every firing it caused through other triggers' `emit` actions. The next one is recorded as suppressed with the reason, and later ones are not recorded. The count goes by the earliest event of the chain the log still holds: when retention removes that event mid-chain, each remaining branch counts afresh from a later event, and removing a trigger, or retention removing old firings, takes those firings out of the count. Fan-out stays bounded by the depth limit either way.
- Each firing has a key: `event/<seq>` for the event that fired it, or `manual/<id>` for a firing by hand. A trigger records at most one firing per key, and each action's event carries the firing's id and the action's position, so it is recorded at most once.
- Finished firings (`done`, `suppressed`, or `failed`) are kept for 30 days, and past 1,000 for one trigger the older ones go once they are an hour old. A firing of an event goes only after the daemon has decided every event up to it, so no event fires twice. A firing by hand goes only by age: its `--id` answers with the firing for 30 days, and after that the same id fires again. Stored trigger commands are kept 30 days on the same terms. Retention runs with the event log's, every hour, in transactions of at most 200 rows, and stops between them when the daemon shuts down.

The daemon records a firing, its `trigger.fired` or `trigger.suppressed` event, and its stored position in the log in one transaction, then runs the actions and marks the firing `done`. If the daemon stops between the two, it runs the actions of every firing still `starting` when it next starts. A firing whose trigger changed in between is marked `failed` and runs nothing.

The daemon evaluates triggers after it records an event and never while a session's change is being published, so a slow store or a long list of triggers does not hold up sessions. It ends a transaction once it holds 32 or more firings, and only between events, so the firings of one event are recorded in one transaction however many triggers match it, up to one per trigger. A pass stops between transactions when the daemon shuts down, and the next start goes on from the stored position. When a pass fails, the daemon tries again after 1 second, doubling the wait up to 1 minute, and sooner when a new event arrives. A firing whose stored definition this build cannot read is marked `failed`, and the other triggers go on.

Events that retention removed before the daemon decided them are not evaluated. The daemon logs the gap and counts the events in `skipped_events`, served with `GET /v2/triggers`. `update` changes a trigger's definition but not the position it matches from; `enable` on a disabled trigger moves that position to the end of the log, and on an enabled one keeps it.

## Commands

| Command | Does |
| --- | --- |
| `vapor trigger add <name> --on <type> (--emit <name> \| --notify <title>)...` | Writes a trigger with one source. Also takes `--match <json>` and `--disabled`. `--file <definition.json>` writes any definition, with trust marks, emit data, the overlap policy, and `reentrant` |
| `vapor trigger ls`, `show <trigger>` | Lists triggers, or prints one with its definition and revision |
| `vapor trigger enable <trigger>`, `disable <trigger>`, `rm <trigger>` | Changes or removes a trigger. Removing it removes its firings |
| `vapor trigger fire <trigger> [--id <id>]` | Fires by hand. The same `--id` fires once however often it is sent, and a repeat finishes a firing an earlier attempt left `starting` |
| `vapor trigger test <trigger> --event <seq>` | Shows what a recorded event would do to the trigger as if it were enabled and created before the event, with no firing in progress. Records and runs nothing |
| `vapor trigger firings <trigger> [--limit <n>]` | Lists recent firings, newest first |

Each command prints the daemon's answer as JSON. The CLI sends writes only to the configured local address, a loopback port or a Unix socket (see [tokens](events.md#tokens) for what that does and does not protect). When `VAPOR_SESSION_TOKEN` is set it sends that token and never reads the local token, which the daemon refuses for trigger writes at this version. Otherwise it uses `VAPOR_AUTH_TOKEN` when set, for a daemon started with `--auth-token`, and else the local token the daemon writes to `~/.local/share/vapor/local-token` at each start. It never sends a cloud token, and refuses a write when `VAPOR_DAEMON_URL` names another host. A daemon run with a non-default state path keeps its token elsewhere, so the CLI's writes to it are refused with 401 unless `VAPOR_AUTH_TOKEN` is set. `--match` and `--file` must hold one JSON object each.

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
| Chain depth | 16 |
| Firings caused by one event | 256 |

A write past a limit is refused with a message naming it. `GET /v2/triggers` returns every trigger, at most 1,000, in one answer, and the firings route returns the newest 500 at most; neither is paged at this version.

Firings and the events triggers record hold ids, counts, names, and the data written in the trigger. They never hold prompt text or anything a session said.
