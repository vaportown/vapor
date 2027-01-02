# Trace a session or a decision in the event log

To tell whether someone saw a question or answered it, check the notification events on the machine where it came from.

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

`vapord` keeps one ordered log per host in `vapor.db`. Each event has a position called `seq`. Substitute a position from your own output.

```sh
vapor event show 9
vapor event ls --after 9 --limit 2
```

The second command starts after position 9, so the first event in this example is the resolution at 10. Save the last position you processed together with the log’s identity. Another machine can have an unrelated event at the same position.

For an exact match use `--type session.ended`. A trailing dot selects a family. For example, `vapor event tail --type harness.` follows changes to subscriptions.

## What an event holds

Here is a session start as it appears in the log. The two timestamps distinguish when the wrapper started the session from when the host recorded it.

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

At position `412`, `subject` is `session/7f2c9a`. Look up `7f2c9a` in the session list. If `session.started` arrives before the daemon has a session record, its subject is `wrapper-session/<id>`. In either case, `data.wrapper_session` holds the wrapper’s ID, `sess-01` in this example.

Other subjects follow the same `<kind>/<id>` convention. A harness change can refer to `harness/<id>` and a lease to `lease/<token>`.

### Distinguish a retry from a second event

The pair `(source, id)` identifies an event. The daemon numbers its own events by position. A wrapper report uses `report/<wrapper session>/<report id>`. If the wrapper sends the same report twice, one event goes in the log.

Vapor keeps a wrapper report ID for 30 days and for at least as long as its event remains in the database. IDs from other producers survive event retention.

## Event types

Run `vapor event types` to see the registry for your daemon. A reserved name can appear in the registry without producing any rows.

| Type | When to look for it |
| --- | --- |
| `session.started`, `session.ended` | A wrapper reports the start or end of a session |
| `session.updated`, `session.removed` | A session record changes or disappears |
| `session.activity.changed`, `session.titled` | A wrapper reports activity or a window title change. The title stays out of the log |
| `session.switch.attempt.rejected` | A harness tried during a switch didn't take over. Check [the reason](#why-did-a-session-stay-on-its-harness) |
| `session.switch.committed` | A session changes harness at a usage limit |
| `session.switch.failed`, `session.switch.cancelled` | A session at its usage limit stays on its harness. Check [the reason](#why-did-a-session-stay-on-its-harness) |
| `session.screen.redrawn` | Vapor read the client's screen wrong and had the client draw it again. `helped` says whether Vapor could read it after that. If the client had sent a control sequence that Vapor doesn't know, `control` has its name, such as `CSI ?6h` |
| `session.native.copied` | Claude Code copies a native session between logins. Check [the copy outcome](#which-copy-did-the-session-use) |
| `approval.requested`, `approval.decided` | A wrapper reports a request for approval or its outcome |
| `approval.launch.observed` | The host records a phase of a launch choice. Inspect `phase` before concluding that the client acted |
| `harness.updated`, `harness.removed`, `harness.usage.observed` | A harness changes, disappears, or reports usage |
| `harness.added`, `harness.held`, `harness.released`, `harness.signed_in` | The person or a session adds a harness or signs in again. Only the person can resume a login paused in an earlier release. Older records can include pauses and resumptions by sessions. `data.by` is `person` or `session`, and `refs.session` names the session |
| `harness.reset.claimed` | The person claims a reset |
| `harness.limit.reached`, `harness.reset_eligible` | A harness hits a limit or has a reset to claim |
| `harness.limit.reset` | A usage window of a harness starts over. `data` has the window, use before and after in basis points, the scheduled and observed times, and `early_by_secs` for an early reset. `vapor harness resets` reads the same resets for 400 days |
| `harness.lease.acquired`, `harness.lease.released` | A session takes or returns a harness lease |
| `notification.opened`, `notification.updated` | The host opens a record, or its content changes |
| `notification.acknowledged`, `notification.snoozed`, `notification.reminded` | Someone marks a record seen or puts it off, or the time it was put off for ends |
| `notification.answered`, `notification.resolved` | The host accepts an answer or closes the record. An answer can produce both events |

Older logs can contain these names. When reading a saved log, use its own event registry to interpret them.

| Type | What changed |
| --- | --- |
| `mission.started`, `mission.ending`, `mission.ended`, `mission.moved` | Mission lifecycle |
| `file.added`, `file.available`, `file.trashed`, `file.restored`, `file.removed` | File availability |
| `files.purge.paused`, `files.quota.changed` | Storage policy |
| `notification.delivered` | The host showed a notification on a device |
| `trigger.created`, `trigger.updated`, `trigger.removed` | A saved rule changed |
| `trigger.fired`, `trigger.suppressed` | A rule ran or reached a limit |
| `trigger.action.finished`, `trigger.action.failed` | A rule recorded an outcome |
| `machine.presence.changed` | The host recorded a change in activity |

### Why did a session stay on its harness?

A session at its usage limit looks for another harness until it has moved. A key that you press there pauses the search. It goes on a minute later, unless you left text in the editor or put a draft aside with Ctrl+S in Claude Code. The log holds each reason once per limit, so three hours of waiting leave one event. Read `why` on `session.switch.failed` and `session.switch.cancelled`.

| Reason | Type | What happened |
| --- | --- | --- |
| `no_room` | `session.switch.failed` | No other harness had room |
| `not_started` | `session.switch.failed` | The client on the next harness didn't get ready |
| `no_answer` | `session.switch.failed` | The daemon didn't say which harness has room |
| `folder` | `session.switch.failed` | The session's folder was gone |
| `person` | `session.switch.cancelled` | You typed into the session |
| `client` | `session.switch.cancelled` | The client went on by itself, or the limit left its screen |
| `record` | `session.switch.cancelled` | The client's record of the conversation changed |

`harness` names the harness at its limit. `to_harness` names the one that Vapor tried last, or is null when it tried none. A later `session.switch.committed` for the same session shows that it moved after all.

Each tried harness that does not take over records a `session.switch.attempt.rejected` event, even when a later harness succeeds. `refs.harness` and `data.harness` name the tried harness. `data` records `stage`, `reason`, `elapsed_ms`, and the client's screen state (`screen`, `blocker`, and frame flags) without recording prompts, terminal output, or login emails.

### Which copy did the session use?

When a session changes Claude Code logins, a copy can exist on a harness the switch passed over. Read `outcome` on `session.native.copied` to tell which copy the wrapper followed.

| Outcome | What happened |
| --- | --- |
| `continued` | The session ran on this copy |
| `removed` | Vapor removed an unused copy on a harness it passed over |
| `kept` | Vapor couldn't establish that the copy was its own and unused, or the launch created a fork under another ID. The session didn't continue on this copy |
| `placement_kept` | The launch failed or passed over the harness. Vapor couldn't establish that the file it placed there was unchanged and also available elsewhere. The file and any older copy it moved aside remain on that harness |

The event identifies the harness and native sessions without naming the login. `from_id` names the source or the session placed for a resume. `to_id` can be null when the wrapper couldn't find the new ID. For a copy the session uses, the wrapper allows up to ten minutes for that lookup.

## Reading the log over HTTP

| Route | What you get |
| --- | --- |
| `GET /v2/meta` | Feature list, type registry, log identity, latest position, and loss counters |
| `GET /v2/events?after=SEQ` | A page of events after a position. Filter by `subject` or `type` (exact name or prefix ending in `.`). Set `limit` from 1 to 500 and `wait` up to 25 seconds |
| `GET /v2/events/stream?after=SEQ` | A WebSocket that sends `hello`, replays events after the position, and follows new events |

1. Look for `events` in the features on `/v2/meta`. A daemon that predates this endpoint returns 404.
2. Request a page starting at `after=0`. Process the events and save `log` with `next`. Request `after=<next>` to continue. Use `head` to see how far the log has advanced.
3. If `log` changes, the database has changed. Start at zero again, as `vapor event tail` does. Shutdown ends page waits and closes streams.
4. If a page includes a `gap`, record the missing range before processing the remaining events. Fetching the same page again won't recover them. The gap starts immediately after your saved position. Every returned event follows the gap and has a position at or below `next`.
5. A filtered page can be empty even if the log advanced. Save `next` after processing the page so the next request skips rows you already checked.

## How the wrapper reports a session

The wrappers for `vapor claude`, `vapor codex`, and `vapor agy` report starts, activity, titles, approvals, limits, switches and why they failed, native copies, and exits. Look for the `reports` feature on `/v2/meta`. Here's the body for `POST /v2/events/reports` that corresponds to the [session start](#what-an-event-holds).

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

The outer `type` names the log event. The inner `event` updates the session list. The wrapper includes the working directory in the report. The event log leaves that directory out.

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

## Report ownership

A wrapper may report only for its own session. A session cannot submit lifecycle events. A session can [ask a question](notifications.md) with `vapor ask`. Only the person can answer it. Never include credentials in an event, test fixture, or report.

## What the tokens protect

The daemon keeps one token for you in `~/.local/share/vapor/local-token`. It also gives each session two tokens: the wrapper sends its reports with one, and the agent uses the other. Both count for that session only, and only when one of its own programs sends them. They stop counting when the session ends. A copy in a transcript or a log is of no use elsewhere, so you have nothing to revoke.

Some requests are yours alone, such as a change to a session's automatic approval. They need your token and a program that belongs to no session. A program belongs to a session when it runs under the wrapper, or when its terminal session began there. If the daemon can't find out where a program came from, it refuses the request and the session goes on.

What you asked a session for, and what its client asks you, can hold a password. Your token opens the two texts for every session, and a session's token only for its own. Other programs can list your sessions without them. Status lines then show passwords and keys as `•••`, also in what `vapor search` prints. While a session is starting, its record holds your request, because the wrapper has no token yet and reads it there.

A [question](notifications.md) and its answer go to you, with your token, and to the programs of the session that asked. The daemon refuses to show them to any other program. How many questions are open is no secret.

An agent works with the rights of your user account. It can open the files that you can open, and a program that it starts can leave the wrapper and the terminal session. So the tokens keep sessions apart and stop mistakes, but they can't stop an agent that sets out to act as you. Among the requests that automatic approval always leaves to you are those that name Vapor's folders or a client's sign-in, and Rex commands that type into a pane. To keep an agent away from your files and tokens, run it under another user account or in a virtual machine.
