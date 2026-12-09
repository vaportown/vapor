# The event log

`vapord` records what happens on a host as events in one ordered log in `vapor.db`. Each event has a position (`seq`), and a reader that keeps the last position it saw can stop, restart, or lose its connection and pick up where it left off.

```console
$ vapor event ls --type session.
     412  2026-12-07T21:04:11.120Z  session.started             session/7f2c9a               internal
     413  2026-12-07T21:04:11.131Z  session.updated             session/7f2c9a               internal
$ vapor event show 412
$ vapor event tail --type harness.
$ vapor event types
```

## What an event holds

Every event has the same envelope:

```json
{
  "seq": 412,
  "id": "report/sess-01/w1f2a-17e3c9d2a4b5c6d7-1",
  "source": "daemon",
  "type": "session.started",
  "time": "2026-12-07T21:04:11.120Z",
  "received": "2026-12-07T21:04:11.131Z",
  "host": "h_41aa",
  "subject": "session/7f2c9a",
  "refs": {"session": "7f2c9a", "harness": "claude:work"},
  "cause": null,
  "depth": 0,
  "trust": "internal",
  "verified": null,
  "data": {"provider": "claude", "harness": "claude:work", "wrapper_session": "sess-01"}
}
```

- `subject` names what the event is about as `<kind>/<id>`: `session/<id>`, `harness/<id>`, or `lease/<token>`. A session's id is the id of its session record, the id the session list shows. The wrapper that runs a session reports its own id for it; the daemon files the report under the session record and keeps the wrapper's id in `data.wrapper_session`. A report for a wrapper session that has no record yet has the subject `wrapper-session/<id>`.
- `id` is the event's identity within its `source`. The daemon numbers its own events by position. A wrapper report carries `report/<wrapper session>/<report id>`, so a report the wrapper sends twice is recorded once. The daemon keeps a report's id for 30 days, as long as the log keeps events, and never while the log holds the event; other producers' ids outlive retention.
- `trust` says how the event reached the log, and the daemon sets it. `internal` means `vapord` observed the change itself, or a report reached it on `POST /v2/events/reports` with the local token or a wrapper token (see [tokens](#tokens)). `legacy` means it arrived through `POST /v1/events/emit`, which any local program can call. The session record update a report causes directly carries the report's mark and names it in `cause`. Later work the daemon does on its own, such as naming the session or waking a Mission, is recorded as `internal`.
- `cause` is the position of the event that led to this one, when there is one. The events of a session a trigger started name the firing's `trigger.fired` event when nothing else caused them, one level deeper than it, so they lead back to the trigger. Only the session's stored record says a trigger started it.
- `data` holds ids, states, counts, and times. It never holds prompt text, session titles, attention messages, working folders, transcript paths, harness labels, or model output. Released clients and plugins receive those through the v1 socket and plugin payloads, in the same bytes as before.

`GET /v2/meta` lists every registered type with its family, whether it is a `fact` or a `state` report, and when the daemon records it relative to the change. Types marked "not emitted yet" are reserved for later producers. `open_families` lists the families whose names are open, today `user.`, with their class and guarantee.

## Today's events

| Type | When |
| --- | --- |
| `session.started`, `session.ended` | A wrapper reports a session starting or ending |
| `session.updated`, `session.removed` | A session record changes or is removed |
| `session.activity.changed`, `session.titled` | A wrapper reports activity or a new window title (the title itself is not recorded) |
| `session.switch.committed` | A session switched harness at a usage limit |
| `session.native.copied` | Vapor had Claude Code copy a session's native session, started under another login, to the login of the harness it moved to. `outcome` is `continued` for the copy the session runs on. On a harness a switch passed over, it is `removed` when Vapor took back a copy nothing used, and `kept` when it could not show that; `kept` also marks a copy a forking launch made under an id other than the fork's, which the session does not follow. `placement_kept` records the native session Vapor placed on a harness for a launch to resume, left there with any older copy it moved aside because Vapor could not show the placement was unchanged and still copied elsewhere; `from_id` names it. `to_id` is missing when the wrapper could not find the copy's id (within 10 minutes for a copy the session runs on). Holds the native session ids and the harness, never the login |
| `harness.updated`, `harness.removed`, `harness.usage.observed` | A harness changes, is removed, or reports usage |
| `harness.limit.reached`, `harness.reset_eligible` | A harness hit a limit, or has a reset to claim |
| `harness.lease.acquired`, `harness.lease.released` | A session takes or returns a harness lease |
| `trigger.created`, `trigger.updated`, `trigger.removed` | A trigger is written, changed, enabled, disabled, or removed |
| `trigger.fired`, `trigger.suppressed` | A trigger fires or is held back. See [triggers](triggers.md) |
| `trigger.action.finished`, `trigger.action.failed` | A trigger's command ended, or failed, timed out, was stopped, or left a result that cannot be known; or a trigger's `start` started a session, did not, or cannot know whether it did. Holds the outcome and exit status, never the command's output, or the session's id and the outcome, never the prompt |
| `user.<name>` | A trigger's `emit` action records it. The `user.` family is open: any well-formed name under it is a type |
| `forum.post.changed` | A Forum question gets an answer, on this host or from another device, while `vapord` runs with `VAPOR_FORUM_WAKE_BY_EVENT=1`. Off by default; `/v2/meta` marks the type emitted only with the switch on |

A Forum question's event is recorded in the transaction that writes the answer, so the log never holds one without the other. Its subject is `post/<id>`, and its id is a hash of the question's id and the clock the answer left on it, the same however the change reached this host. Its data names the post, its kind, the state before and after (`open`, `answered`, or `null` when unknown), and the Mission the question belongs to, when there is one. An event `vapord` records at start, for an answer an older build or a run with the switch off wrote, carries `"reconciled": true`. The question, the answer, and who wrote either stay out:

```json
{"post": "post/q-7f2c9a", "kind": "question", "from_state": "open", "to_state": "answered", "mission": "guide"}
```

Session and harness state lives in `pool.json` and the session table, outside the database transaction that records an event. When `vapord` starts it compares the state it loaded with the last `session.updated` or `harness.updated` the log holds for each one, and records a correcting event with `"reconciled": true` for each difference, all in one transaction. A harness's session counts are not part of that state: leases change them, and the lease events record it.

When `vapor.db` is busy, held by another program or by the daemon's own work waiting on one, `vapord` waits at most 50 ms in all to record an event and then sends the broadcast without it. The 50 ms covers looking up whether a trigger started the event's session, and the append. It starts once the session table has taken the change and the event has its place among other publishes. It does not cover four other waits on `vapor.db` on the way to a broadcast, which can hold it while the database is busy: the session table's wait for a save of it, the session's notification record, the lookup of a Mission run when a Mission's session ends, and the report route's check for a report it already recorded. `/v2/meta` reports how many events the log lost this way since the daemon started (`log.lost`) and when the latest was lost. A wrapper report counts once, from its first failed write until a repeat records it, however often its repeats fail; one held past the 256 the daemon keeps and then applied again counts again.

## Reading the log over HTTP

| Route | Purpose |
| --- | --- |
| `GET /v2/meta` | The features this daemon serves (`events`, `triggers`, and `reports`, each from the build that added it), the log's identity, latest position, and lost count, and the type registry |
| `GET /v2/events?after=SEQ` | One page of events after a position. Also takes `limit` (1 to 500), `type` (exact, or a prefix ending in `.`), `subject`, and `wait` (up to 25 seconds for a new event) |
| `GET /v2/events/stream?after=SEQ` | A WebSocket that sends a `hello` frame, replays events after a position, and then sends each new one |

A page carries `next`, the position to ask after next, `head`, the latest position, and `log`, the identity of the log. The identity changes only when `vapor.db` is made again; a reader that sees it change holds a position from the old log and starts again from 0, as `vapor event tail` does. A client learns that a daemon serves the log from the `events` feature in `/v2/meta`. A daemon older than the log answers 404 there. When `vapord` shuts down, open page waits return and streams close.

The log keeps events for 30 days and at most 250,000 of them, removing the oldest first. A reader whose position is older than what remains receives a `gap` with the first and last removed positions, then the events after it. The newest state event of each harness and session stays in the database below that point, where no page reads it, so the comparison at start has something to compare with.

## How the wrapper reports a session

`vapor claude`, `vapor codex`, and `vapor agy` tell `vapord` when the session starts, changes activity, gets a title, switches harness, reaches a limit, copies a native session to another login, and ends. A daemon that lists the `reports` feature in `/v2/meta` takes these on `POST /v2/events/reports`:

```json
{"id": "w1f2a-17e3c9d2a4b5c6d7-1", "type": "session.started", "event": {"type": "session_started", "session_id": "sess-01", ...}}
```

`event` is the same v1 event the wrapper sends to `POST /v1/events/emit`, so a report changes the session list and reaches v1 subscribers and plugins in the same bytes. `type` names the log event it is recorded as. `id` is 1 to 64 letters, digits, `-`, `_`, `.`, or `:`; a report with an id the session already used changes nothing and is answered as the first was. The body is at most 64 KiB.

A report is answered once the log holds its event. When the store does not take the event in time, the daemon answers 503, and the wrapper sends the same report again; the session list change and the broadcast are made once, and the repeat only records the event. The daemon keeps up to 256 such reports in memory for their repeats: a repeat after a daemon restart, or after more than 256 others were held, is applied again, so its session list change and broadcast happen a second time. When the store cannot say whether it holds a report, the daemon answers 503 and applies nothing. Either way the wrapper sends a report answered 503 twice more at most and then drops it, without sending it through v1.

A daemon that answers 404 on `/v2/meta` predates the route, and the wrapper reports through v1 as before. A daemon whose `/v2/meta` registry does not list a report's type gets no report of that type, since neither of its routes could read it. When a newer daemon refuses a report, the wrapper prints a line of its own once, naming the status code, never the daemon's words, and sends that report through v1; it prints four such lines at most. When the connection fails at once or the daemon answers 503, the wrapper sends the same report again, twice at most, and then drops it rather than send it through v1, where it would be recorded a second time. A report or `/v2/meta` request that times out is not sent again, so a daemon that hangs costs a report one timeout, as v1 does, and after a `/v2/meta` timeout the wrapper reports through v1 for 30 seconds before it asks again.

## Tokens

Every `/v2` request that changes state sends `Authorization: Bearer <token>`. Three tokens exist at this version:

| Token | Who holds it | What it may do |
| --- | --- | --- |
| Local token | Your own programs: the `vapor` CLI and the wrapper read it from `~/.local/share/vapor/local-token`, beside `vapor.db` | Acts as you: writes triggers, and sends any report for any session, recorded `internal`. `vapord` writes a new one at each start, in a file only your user can read |
| Wrapper token | The wrapper of one session, in its memory only | Sends that session's reports, and nothing else. A report for another session is refused with 403 |
| Session token | Issued with the wrapper token for the agent inside the session | Nothing yet: the daemon refuses it on reports and trigger writes with 403 and the reason |

The wrapper sends its first report with the local token, and the answer carries the session's wrapper token and session token; later reports carry the wrapper token. Only the first report sent with the local token for a session that has no pair, and a repeat of that same report, is answered with them; any other report sent with the local token is applied and answered without tokens. The tokens live in the daemon's memory, never on disk, until the daemon restarts or drops the pair to make room past 1,024 sessions, not until the session ends. The wrapper never passes its token to the agent or writes it anywhere. When `vapord` restarts it forgets them, refuses the wrapper token with 401, and the wrapper sends the report again with the new local token, which returns a new pair. A daemon started with `--auth-token` takes that token on every route, so with `VAPOR_AUTH_TOKEN` set the wrapper reports with it instead.

A report sent with the local token is yours, and is recorded `internal`, whatever its kind and session. So any program that can read the local token file can report for any session and fire triggers on it, as it can by writing a trigger. The wrapper token narrows a wrapper to its own session.

This version does not pass the session token to the agent's process. When `VAPOR_SESSION_TOKEN` is set, the CLI sends it and never reads the local token, and a wrapper started there reports through v1 and says so. An agent runs as your user and could read the local token file, as it can run any command you can; the tokens give each writer its scope on the normal path, not protection from a program that sets out to act as you.

The CLI and the wrapper send the local token only to the configured local address, a loopback port or a Unix socket, never to a daemon named by a network address, and never send a cloud token to the daemon. Every user of the machine shares the loopback ports: a program that takes the daemon's port while `vapord` is stopped receives the local token, which stops working when `vapord` next starts and writes a new one. A daemon started with `--socket` in a folder only you can write is not open to this. A daemon run with a non-default state path keeps its token beside its own database, where they do not look, so their writes to it need `VAPOR_AUTH_TOKEN`, and the wrapper reports to it through v1.

## Requests from web pages

Every `/v2` route refuses a request that carries an `Origin` header, a `Sec-Fetch-Site` other than `none`, or a `Host` other than the loopback address and the daemon's port, so a web page cannot read the log even when its name resolves to `127.0.0.1`. Requests that change state must also send `Content-Type: application/json`, which a page cannot send without a preflight that no route grants, and one of the [tokens](#tokens). A page holds none of them and cannot reach a route even with one. The [trigger](triggers.md) routes and the report route are the `/v2` routes that change state. The v1 routes keep the rules released clients depend on.

The log is not readable through Cloud Relay. `/v2/meta` is.
