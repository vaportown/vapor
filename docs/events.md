# The event log

`vapord` records what happens on a host as events in one ordered log in `vapor.db`. Each event has a position (`seq`), and a reader that keeps the last position it saw can stop, restart, or lose its connection and pick up where it left off.

```console
$ vapor event ls --type session.
     412  2026-12-07T21:04:11.120Z  session.started             session/7f2c9a               legacy
     413  2026-12-07T21:04:11.131Z  session.updated             session/7f2c9a               legacy
$ vapor event show 412
$ vapor event tail --type harness.
$ vapor event types
```

## What an event holds

Every event has the same envelope:

```json
{
  "seq": 412,
  "id": "412",
  "source": "daemon",
  "type": "session.started",
  "time": "2026-12-07T21:04:11.120Z",
  "received": "2026-12-07T21:04:11.131Z",
  "host": "h_41aa",
  "subject": "session/7f2c9a",
  "refs": {"session": "7f2c9a", "harness": "claude:work"},
  "cause": null,
  "depth": 0,
  "trust": "legacy",
  "verified": null,
  "data": {"provider": "claude", "harness": "claude:work", "wrapper_session": "sess-01"}
}
```

- `subject` names what the event is about as `<kind>/<id>`: `session/<id>`, `harness/<id>`, or `lease/<token>`. A session's id is the id of its session record, the id the session list shows. The wrapper that runs a session reports its own id for it; the daemon files the report under the session record and keeps the wrapper's id in `data.wrapper_session`. A report for a wrapper session that has no record yet has the subject `wrapper-session/<id>`.
- `trust` says how the event reached the log, and the daemon sets it. `internal` means `vapord` observed the change itself. `legacy` means it arrived through `POST /v1/events/emit`, which any local program can call. The session record update such a report causes directly is `legacy` too and names the report in `cause`. Later work the daemon does on its own, such as naming the session or waking a Mission, is recorded as `internal`.
- `cause` is the position of the event that led to this one, when there is one.
- `data` holds ids, states, counts, and times. It never holds prompt text, session titles, attention messages, working folders, transcript paths, harness labels, or model output. Released clients and plugins receive those through the v1 socket and plugin payloads, in the same bytes as before.

`GET /v2/meta` lists every registered type with its family, whether it is a `fact` or a `state` report, and when the daemon records it relative to the change. Types marked "not emitted yet" are reserved for later producers. `open_families` lists the families whose names are open, today `user.`, with their class and guarantee.

## Today's events

| Type | When |
| --- | --- |
| `session.started`, `session.ended` | A wrapper reports a session starting or ending |
| `session.updated`, `session.removed` | A session record changes or is removed |
| `session.activity.changed`, `session.titled` | A wrapper reports activity or a new window title (the title itself is not recorded) |
| `session.switch.committed` | A session switched harness at a usage limit |
| `harness.updated`, `harness.removed`, `harness.usage.observed` | A harness changes, is removed, or reports usage |
| `harness.limit.reached`, `harness.reset_eligible` | A harness hit a limit, or has a reset to claim |
| `harness.lease.acquired`, `harness.lease.released` | A session takes or returns a harness lease |
| `trigger.created`, `trigger.updated`, `trigger.removed` | A trigger is written, changed, enabled, disabled, or removed |
| `trigger.fired`, `trigger.suppressed` | A trigger fires or is held back. See [triggers](triggers.md) |
| `user.<name>` | A trigger's `emit` action records it. The `user.` family is open: any well-formed name under it is a type |

Session and harness state lives in `pool.json` and the session table, outside the database transaction that records an event. When `vapord` starts it compares the state it loaded with the last `session.updated` or `harness.updated` the log holds for each one, and records a correcting event with `"reconciled": true` for each difference, all in one transaction. A harness's session counts are not part of that state: leases change them, and the lease events record it.

When `vapor.db` is busy, held by another program or by the daemon's own work waiting on one, `vapord` waits at most 50 ms in all to record an event and then sends the broadcast without it. `/v2/meta` reports how many events the log lost this way since the daemon started (`log.lost`) and when the latest was lost.

## Reading the log over HTTP

| Route | Purpose |
| --- | --- |
| `GET /v2/meta` | The features this daemon serves (`events`, and `triggers` from the build that added them), the log's identity, latest position, and lost count, and the type registry |
| `GET /v2/events?after=SEQ` | One page of events after a position. Also takes `limit` (1 to 500), `type` (exact, or a prefix ending in `.`), `subject`, and `wait` (up to 25 seconds for a new event) |
| `GET /v2/events/stream?after=SEQ` | A WebSocket that sends a `hello` frame, replays events after a position, and then sends each new one |

A page carries `next`, the position to ask after next, `head`, the latest position, and `log`, the identity of the log. The identity changes only when `vapor.db` is made again; a reader that sees it change holds a position from the old log and starts again from 0, as `vapor event tail` does. A client learns that a daemon serves the log from the `events` feature in `/v2/meta`. A daemon older than the log answers 404 there. When `vapord` shuts down, open page waits return and streams close.

The log keeps events for 30 days and at most 250,000 of them, removing the oldest first. A reader whose position is older than what remains receives a `gap` with the first and last removed positions, then the events after it. The newest state event of each harness and session stays in the database below that point, where no page reads it, so the comparison at start has something to compare with.

## Requests from web pages

Every `/v2` route refuses a request that carries an `Origin` header, a `Sec-Fetch-Site` other than `none`, or a `Host` other than the loopback address and the daemon's port, so a web page cannot read the log even when its name resolves to `127.0.0.1`. Requests that change state must also send `Content-Type: application/json` and `Authorization: Bearer <token>`, where the token is in the `local-token` file beside `vapor.db`, readable only by your user and replaced each time `vapord` starts. The [trigger](triggers.md) routes are the `/v2` routes that change state. The v1 routes keep the rules released clients depend on.

The log is not readable through Cloud Relay. `/v2/meta` is.
