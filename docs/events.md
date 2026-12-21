# Trace a session or a decision in the event log

Did someone see a question, or did they answer it? Look for two event types on the host where the question came from.

```sh
vapor event ls --type notification.
```

Here are four rows from [the notification exercise](notifications.md#try-a-question-you-can-answer-yourself), with an example ID and the timestamps and trust marks omitted.

```text
 7  notification.acknowledged  notification/ntf_0123456789abcdef
 8  notification.snoozed       notification/ntf_0123456789abcdef
 9  notification.answered      notification/ntf_0123456789abcdef
10  notification.resolved      notification/ntf_0123456789abcdef
```

The last column ties four events to one question. Position 9 records an answer. A resolution on its own could also mean the question expired or the asker withdrew it. To see the decision text, open the notification on the host.

## Read the next page

<!-- claim[event.log] -->
`vapord` keeps one ordered log per host in `vapor.db`. Each event has a position called `seq`. Substitute a position from your own output.

<!-- watch[event.log] -->
```sh
vapor event show 9
vapor event ls --after 9 --limit 2
```

<!-- claim[event.log] -->
The second command starts after position 9, so the first event in this example is the resolution at 10. Save the last position you processed together with the log’s identity. Another machine can have an unrelated event at the same position.

<!-- watch[event.log] -->
Use `vapor event types` to see the event names this host understands. For an exact match use `--type session.ended`. A trailing dot selects a family. For example, `vapor event tail --type harness.` follows changes to subscriptions. To test whether a rule would act on an earlier event, pass its position to [`vapor trigger test`](triggers.md#test-a-trigger-before-enabling-it).

## What an event holds

Here is a session start as it appears in the log. The two timestamps distinguish when the wrapper started the session from when the host recorded it.

<!-- watch[event.log,event.content] -->
```json
{
  "seq": 412,
  "id": "report/sess-01/w1f2a-17e3c9d2a4b5c6d7-1",
  "source": "daemon",
  "type": "session.started",
  "time": "2026-12-07T21:04:11.000Z",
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

### Identify the session

<!-- claim[event.log] -->
At position `412`, `subject` is `session/7f2c9a`. Look up `7f2c9a` in the session list. If `session.started` arrives before the daemon has a session record, its subject is `wrapper-session/<id>`. In either case, `data.wrapper_session` holds the wrapper’s ID, `sess-01` in this example.

Other subjects follow the same `<kind>/<id>` convention. A harness change can refer to `harness/<id>` and a lease to `lease/<token>`.

### Distinguish a retry from a second event

The pair `(source, id)` identifies an event. The daemon numbers its own events by position. A wrapper report uses `report/<wrapper session>/<report id>`. If the wrapper sends the same report twice, one event goes in the log.

Vapor keeps a wrapper report ID for 30 days and for at least as long as its event remains in the database. IDs from other producers survive event retention.

### Follow a chain of events

Look up `cause` as a position in this log. If a trigger launched a session and nothing more specific caused the event, `cause` points to `trigger.fired` and `depth` is one greater than the firing's depth. The daemon gets the trigger association from the session's stored record.

The daemon assigns `trust`. Here is how to interpret it.

| Mark | Origin |
| --- | --- |
| `internal` | The daemon observed the change, or it accepted a report on `POST /v2/events/reports` with the person's or wrapper's [token](#tokens) |
| `legacy` | A local program sent the event to `POST /v1/events/emit`. Triggers ignore these by default |

A report can cause the session record to change. That change points to the report and inherits its trust mark. If the daemon later names the session or wakes a Mission independently, that work gets its own `internal` mark.

<!-- claim[event.content] -->
Built-in events carry IDs, states, counts, and times. They leave out prompts, window titles, attention messages, working directories, transcript paths, harness labels, and model output. Look in the corresponding client for those details.

<!-- claim[event.content] -->
A [trigger](triggers.md) can write a `user.` event with the `data` you supply. Anyone who can read the log can see that data. Keep private text out of it. The v1 socket and plugin payloads have their own formats and can contain text.

## Event types

For the list on your host, run `vapor event types` or read `event_types` in `GET /v2/meta`. Each entry has a family, a class (`fact` or `state`), a recording guarantee, and an `emitted` flag. A reserved name with `emitted: false` can appear in the registry without producing any rows. Check `open_families` for names you can define.

| Type | When to look for it |
| --- | --- |
| `session.started`, `session.ended` | A wrapper reports the start or end of a session |
| `session.updated`, `session.removed` | A session record changes or disappears |
| `session.activity.changed`, `session.titled` | A wrapper reports activity or a window title change. The title stays out of the log |
| `session.switch.committed` | A session changes harness at a usage limit |
| `session.native.copied` | Claude Code copies a native session between logins. Check [the copy outcome](#which-copy-did-the-session-use) |
| `approval.requested`, `approval.decided` | A wrapper reports a request for approval or its outcome |
| `approval.launch.observed` | The host records a phase of a launch choice. Inspect `phase` before concluding that the client acted |
| `harness.updated`, `harness.removed`, `harness.usage.observed` | A harness changes, disappears, or reports usage |
| `harness.limit.reached`, `harness.reset_eligible` | A harness hits a limit or has a reset to claim |
| `harness.limit.reset` | A usage window of a harness starts over. `data` has the window, use before and after in basis points, the scheduled and observed times, and `early_by_secs` for an early reset. `vapor harness resets` reads the same resets for 400 days |
| `harness.lease.acquired`, `harness.lease.released` | A session takes or returns a harness lease |
| `mission.started`, `mission.ending`, `mission.ended`, `mission.moved` | The [Mission actor](mission-actor.md) starts, begins or finishes ending a Mission, or moves it |
| `file.added`, `file.available`, `file.trashed`, `file.restored`, `file.removed` | A file enters the library, becomes available, goes to the trash, returns, or leaves the library |
| `files.purge.paused`, `files.quota.changed` | The host pauses file removal or changes its storage quota |
| `notification.opened`, `notification.updated`, `notification.delivered` | The host opens, changes, or delivers a notification |
| `notification.acknowledged`, `notification.snoozed`, `notification.reminded` | Someone marks a record seen, pauses reminders, or the host issues a reminder |
| `notification.answered`, `notification.resolved` | The host accepts an answer or closes the record. An answer can produce both events |
| `trigger.created`, `trigger.updated`, `trigger.removed` | Someone adds, edits, enables, disables, or removes a trigger |
| `trigger.fired`, `trigger.suppressed` | A trigger fires or a limit holds it back. See [triggers](triggers.md) |
| `trigger.action.finished`, `trigger.action.failed` | A command or session launch returns an outcome. Look for the exit status or session ID. A timeout or uncertain result can count as failure. Command output and prompts stay out |
| `user.<name>` | A trigger runs `emit`. You can choose any valid name under `user.` |
| `machine.presence.changed` | The person at this host becomes away, idle, typing, watching, on a call, sharing, available, or unknown, and the new state holds for 10 seconds. `vapor presence` reads the current state |
| `forum.post.changed` | A Forum question gets an answer on this host or another device with [event-based wake enabled](#did-the-forum-answer-reach-this-host) |

### Which copy did the session use?

When a session changes Claude Code logins, a copy can exist on a harness the switch passed over. Read `outcome` on `session.native.copied` to tell which copy the wrapper followed.

| Outcome | What happened |
| --- | --- |
| `continued` | The session ran on this copy |
| `removed` | Vapor removed an unused copy on a harness it passed over |
| `kept` | Vapor couldn't establish that the copy was its own and unused, or the launch created a fork under another ID. The session didn't continue on this copy |
| `placement_kept` | The launch failed or passed over the harness. Vapor couldn't establish that the file it placed there was unchanged and also available elsewhere. The file and any older copy it moved aside remain on that harness |

The event identifies the harness and native sessions without naming the login. `from_id` names the source or the session placed for a resume. `to_id` can be null when the wrapper couldn't find the new ID. For a copy the session uses, the wrapper allows up to ten minutes for that lookup.

### Did the Forum answer reach this host?

Start `vapord` with `VAPOR_FORUM_WAKE_BY_EVENT=1` to turn on this event. The default is off. Check `emitted` for `forum.post.changed` on the host you're reading.

While enabled, the daemon writes the answer and event in the same transaction. The subject is `post/<id>`. The ID comes from the question's ID and the answer's clock, so the same answer gets the same ID regardless of how it arrived. Here is the data for a question belonging to a Mission.

```json
{"post": "post/q-7f2c9a", "kind": "question", "from_state": "open", "to_state": "answered", "mission": "guide"}
```

A state can be `null` when unknown. This record omits names and message text. An answer written by an earlier build or while the switch was off can appear at startup with `"reconciled": true`.

### What if a live update is missing from the log?

Read `log.lost` and `log.last_lost` in `GET /v2/meta`. A busy database can delay the log while live readers get the update. The count covers this daemon run. A wrapper report that fails repeatedly counts once while the daemon remembers it. If a later retry succeeds, you can find the event in the log. A report evicted from the [retry buffer](#how-the-wrapper-reports-a-session) can count again.

The daemon allows 50 ms for the trigger lookup and event append combined. The clock starts after the session table accepts the change and the event has its turn to publish. Four other operations can delay delivery outside that allowance.

- Wait for a save of the session table.
- Update the session's notification.
- Find the Mission run when its session ends.
- Check whether a report has already reached the log.

The session table and `pool.json` can change outside the log transaction. On startup, `vapord` compares loaded sessions and harnesses with their last recorded states. It writes corrections together with `"reconciled": true`. Lease events track changes in session counts separately.

## Reading the log over HTTP

| Route | What you get |
| --- | --- |
| `GET /v2/meta` | Feature list, type registry, log identity, latest position, and loss counters |
| `GET /v2/events?after=SEQ` | A page of events after a position. Filter by `subject` or `type` (exact name or prefix ending in `.`). Set `limit` from 1 to 500 and `wait` up to 25 seconds |
| `GET /v2/events/stream?after=SEQ` | A WebSocket that sends `hello`, replays events after the position, and follows new events |

1. Look for `events` in the features on `/v2/meta`. A daemon that predates this endpoint returns 404.
2. Request a page starting at `after=0`. Process the events and save `log` with `next`. Request `after=<next>` to continue. Use `head` to see how far the log has advanced.
3. If `log` changes, the database has changed. Start at zero again, as `vapor event tail` does. Shutdown ends page waits and closes streams.
4. If a page includes a `gap`, record the missing range before processing the remaining events. Fetching the same page again won't recover them.

The log retains at most 250,000 events for up to 30 days, oldest out first. The newest state event for each harness and session can survive below the cutoff for the startup comparison. Those rows stay out of pages.

## How the wrapper reports a session

The wrappers for `vapor claude`, `vapor codex`, and `vapor agy` report starts, activity, titles, approvals, limits, switches, native copies, and exits. Look for the `reports` feature on `/v2/meta`. Here's the body for `POST /v2/events/reports` that corresponds to the [session start](#what-an-event-holds).

```json
{
  "id": "w1f2a-17e3c9d2a4b5c6d7-1",
  "type": "session.started",
  "event": {
    "type": "session_started",
    "session_id": "sess-01",
    "account_id": "claude:work",
    "provider": "claude",
    "cwd": "/src/example",
    "started_at_secs": 1796677451
  }
}
```

The outer `type` names the log event. The inner `event` is the v1 payload that updates the session list and reaches v1 subscribers and plugins. Compare the working directory here with the fields in the log. A report fits within 64 KiB. Use 1 to 64 ASCII letters, digits, or `-`, `_`, `.`, and `:` in its ID.

### When to expect a retry

A successful response means the log holds the event. Reuse the report ID for a retry of that report in the same wrapper session. A new ID can apply the change twice.

| Observation | What the wrapper does |
| --- | --- |
| `/v2/meta` returns 404 or omits `reports` | Use `POST /v1/events/emit` |
| A registry lacks the report type | Skip the report because neither route understands it |
| `/v2/meta` times out | Use v1 for 30 seconds before checking again |
| The report returns 401 | Discard the stale wrapper credential and retry once with the person's credential |
| A report gets a 404 or another refusal below 500 after any credential retry | Explain the status and fall back to v1. The wrapper writes its own text, once per reason and up to four warnings per process |
| Immediate connection failure or 503 | Retry the same report at most twice, then drop it. Sending it over v1 could record it twice |
| Report timeout or another server error | Drop the report without retrying |

A 503 can happen at two points. If the store can't tell whether it already holds the event, the daemon applies nothing. If the log write fails **after** the session list changed and subscribers received the event, the daemon can finish the log write on retry without repeating those effects.

That second path depends on an in-memory buffer for up to 256 reports. A daemon restart or eviction can cause a retry to update the session list and broadcast again. Don't count broadcasts to measure session starts.

## Tokens

For v2 event reports and trigger writes, the daemon identifies the writer through `Authorization: Bearer <token>`. Use the CLI to send requests. It handles the credentials.

| Writer | Scope |
| --- | --- |
| Person | Can write triggers and report for any session. The daemon marks accepted reports `internal` |
| Wrapper | Can report only for its own session. Another session's report or a trigger write gets 403 |
| Session | Cannot report lifecycle events or write triggers. Can [ask a question and withdraw its own request](notifications.md#routes). Answering requires the person |

The first report normally uses the person's local token. If the session has no token pair, the response gives the wrapper one credential for reporting and another for the session. A retry of that first report can recover the pair. Other reports sent with the person's credential get no pair while this one exists.

- **Wrapper credential.** The wrapper keeps it in memory and uses it for later reports. It never passes this credential to the client.
- **Session credential.** The wrapper reports its start after the launch checks and waits up to three seconds before starting the first client. A client receives `VAPOR_SESSION_TOKEN` when the wrapper has the session credential at launch. A late response can reach a later client after a switch. It cannot change a running client’s environment. A nested wrapper with that variable set uses v1 for reports and tells you why.
- **Lifetime.** The daemon keeps up to 1,024 pairs in memory. Ending a session does not immediately remove its pair. A restart forgets all pairs. At capacity, the daemon evicts the least recently used pair.

### Where local credentials apply

At startup `vapord` writes a new local token beside `vapor.db`. The default file is `~/.local/share/vapor/local-token`, readable only by its owner. A program running under your user can act with your authority. Treat commands and plugins you run as that user accordingly.

The CLI and wrapper send the local token only to a configured loopback address or Unix socket. They keep cloud credentials separate. Other users of the machine share loopback ports. While the daemon is stopped a different listener could receive a credential that expires on restart. On a shared machine, use `--socket` in a directory only you can write.

If the daemon uses a different database folder, the clients won't find its local token at the default path. A daemon configured with `--auth-token` accepts the matching `VAPOR_AUTH_TOKEN`. Without a usable reporting credential the wrapper can fall back to v1.

## Requests from web pages

On a loopback listener, v2 checks `Host` against a loopback name and the daemon's port. A request carrying `Origin`, or `Sec-Fetch-Site` with a value other than `none`, is refused. POST, PUT, and PATCH requests also require `Content-Type: application/json`. The daemon does not grant a browser preflight for these writes.

Use the local client for the event log. Cloud Relay can serve `/v2/meta`, but it does not expose the log or allow these writes. The v1 routes have separate access rules.
