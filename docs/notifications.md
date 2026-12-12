# Notifications

A notification is one record on this host's daemon: something that needs you, a report, or a problem. Every surface reads the same records and the same needs-you count.

## Records

Each record has a key, a kind, where it came from, how urgent it is, a title, and a lifecycle.

- **Kind.** `needs_you` waits on you; `report` tells you something; `problem` names something that went wrong.
- **Need.** A `needs_you` record says what it needs: `permission`, `question`, `auth`, `limit`, `error`, `handoff`, `review`, `pending`, or `followup`.
- **Origin.** `declared` when an agent or a person asked through `vapor ask`, `vapor report`, or the route; `detected` when Vapor saw it in what the session reported.
- **Urgency.** `passive`, `active`, or `time_sensitive`. A report and a follow-up are passive: they are listed and never counted or delivered.
- **Key.** While a record is unresolved, no other unresolved record has its key, so a need reported again updates the record it opened. A key a session gives sits under that session, so two sessions with the same key have two records. Once a record resolves, its key opens a new record.
- **Lifecycle.** `open`, then `acknowledged` if you acknowledge it, then `resolved` with a reason: `answered`, `cleared`, `expired`, `withdrawn`, or `superseded`. Acknowledging marks the record seen: it stays open, still counts, and is still reminded until it resolves. A snooze hides the record and silences it until its time, then it returns and is delivered again. A resolved record's lifecycle does not change.

When a session reports that it waits on a permission, a question, a sign-in, a usage limit, or an error, the daemon opens a `detected` record in the same call that applies the report, before the change is broadcast. When the session reports the need is gone, because you answered in the terminal, the record resolves as `cleared`. When the session ends, its records are withdrawn. A detected record offers only "open the session": Vapor does not answer a prompt it saw on a terminal.

For a wrapper approval, the wrapper reports a sequence number under its own session ID. The daemon keeps its first reported answer. If the session closes first, a later answer can correct the withdrawal. After a daemon restart, a retained authenticated answer in the local event journal prevents a replay from reopening that approval.

Rex's blocked status identifies a pane and its current activity. Following a question into another pane requires an explicit request identity shared by the two panes.

The daemon declares one record of its own: when it cannot renew a Claude Code sign-in that expires within 3 days, it opens an `auth` record keyed `claude-login-expiry:<harness-id>`, whose Renew sign-in action starts a renewal. See [Claude Code sign-in renewal](harness-sign-in.md).

The needs-you count is the number of unresolved `needs_you` records that are not passive, snoozed ones included, from one query.

## Answers

An answer applies once. The first answer resolves the record; a second, from any surface, is refused with `409` and the answer that applied. An answer may name the version it saw (`seen_updated`); if the record changed after that version, the answer is refused with `409` and the current record. A `request_id` belongs to the writer that first sent it: that writer's repeat returns the first response, and another writer's use of it is refused with `400` and nothing about the first request.

This version delivers answers by mailbox: the answer waits on the record, and the asker reads it with `GET /v2/notifications/<id>/answer?wait=<seconds>`. A record that asks for another answer path is refused when it is opened.

## Routes

All routes are under `/v2` and behind the same page guard as the rest of `/v2`: a request with an `Origin` header, a `Sec-Fetch-Site` other than `none`, or a `Host` that is not the listener's own address is refused, and a write must be `application/json` with a token.

| Route | Person's token | Session token | Wrapper token |
| --- | --- | --- | --- |
| `GET /notifications`, `/notifications?count_only=1`, `/notifications/<id>`, `/notifications/<id>/answer?wait=` | yes | yes | yes |
| `POST /notifications` (open) | yes | yes, for its own session | no |
| `POST /notifications/<id>/answer`, `acknowledge`, `snooze` | yes | no | no |
| `POST /notifications/<id>/resolve` | yes | `withdrawn` only, for what its own session asked | no |

Notification writes are accepted only through a loopback listener or the daemon's socket. Through Cloud Relay none of these routes is forwarded, and a listener on another interface refuses every notification write. Reads are not limited to a session's own records: every token that reads `/v2` reads them all.

A local app that sees `local-notification-answer-v1` in `/v2/meta` sends the host ID, notification ID and exact `updated` timestamp it displayed. It posts the chosen action and value or text to `/v2/notifications/{id}/answer` with `host_id`, `seen_updated` and a new `request_id`. If the reply is lost, the app reads the record again. It may resend the identical submission with the same request ID only while that version is still open. A changed answer needs a fresh request. The host verifies the named host and local person, then checks the mailbox version and the action offered to the Mac form during the write. An answer at or after the deadline receives the recorded expiration. Only the first committed answer can trigger a follow-up effect.


A session's token writes as that session: its record names its own session whatever the body says, and the token cannot answer, acknowledge, or snooze. Vapor's wrapper gives a client it starts the session's token as `VAPOR_SESSION_TOKEN` when it holds one, and `vapor ask` and `vapor report` then send that token and nothing else. The wrapper receives the token in the daemon's answer to the session's first report, which it sends after the first client starts. So today only a client started after that, in practice after a harness rotation, gets it. The first client of a session, a resumed session, a session a trigger started, and every session of an older wrapper run without one. Without one, these commands send the local token and name the session. Only `open` records such a write as the session's: `declared`, with the session as its source, never as the person's. A resolve, acknowledgement or snooze sent with the local token is recorded as the person’s. An answer also requires the local-person checks described above. This is one layer, not confinement: a program running as the same user can still read the local token.

## Delivery

Delivery rules are triggers. The daemon writes these built-in triggers with owner `core` when they are missing, at every start; `vapor trigger ls` lists them, and `vapor trigger disable` switches one off and `enable` back on. No route renames, edits, or removes one:

| Trigger | Fires on | Delivers to |
| --- | --- | --- |
| `core.needs-you-here` | a declared `needs_you` record opened, or its urgency rose | `present` |
| `core.needs-you-remind` | a reminder of a declared `needs_you` record | `present` |
| `core.problem` | a declared `problem` opened | `mac` |

Each fires only on a `declared` record. A delivery is one row per record, surface, and round; a round is the opening, then each reminder, each ended snooze, and each rise in urgency. A delivery to a record that is resolved, passive, or snoozed is written as suppressed with the reason. Reminders of a declared `needs_you` record that is not passive come 5 minutes after opening, then doubling to at most an hour, until it resolves; acknowledging does not stop them. Nothing shows these rows yet: the surfaces that read them come later.

## Commands

```
vapor notification ls [--all] [--session <session>] [--limit <n>]
vapor notification show <id>
vapor notification status
vapor notification ack <id>
vapor notification snooze <id> --for <seconds | 10m | 2h | 1d>
vapor notification answer <id> (--choose <option>... | --reply <text> | --action <id>) [--seen <updated>]
vapor notification resolve <id> [--reason withdrawn]
vapor ask <question...> [--choice <option>]... [--many] [--wait <seconds> | --no-wait] [--key <key>]
vapor ask --forum <question...>
vapor report <title...> [--body <text>] [--problem]
```

`vapor ask` waits for the answer, prints it, and exits 0 when the person answered, 3 when the question expired, 4 when it was withdrawn or replaced, 5 when the person dismissed it, and 2 when the wait ran out first. Each `vapor ask` is its own request; `--key` finds the open question with that key instead of opening a second one. `--forum` asks the Mission's Forum. `vapor mission ask-question --text` asks the Forum in a Mission pass and runs `vapor ask` elsewhere.

## Retention

The host keeps notification records locally. Thirty days after a record resolves, the host removes its body, detail, answer text, and any title an agent supplied. It also removes local command request IDs and their saved responses after thirty days. Events carry IDs and states without the text an agent or a person wrote.

A paired iPhone can check whether its answer reached the host after the text expires. The grant keeps the phone's request ID and a fingerprint of the submission so the host can recognize an identical retry. The receipt contains no answer text. Revoke the grant to remove the receipt.

## Review one mailbox form for a paired iPhone

The host owner can review one `needs_you` mailbox request for one signed-in iPhone. The review names the host, device, notification, exact `updated` timestamp, and actions offered on iOS. Preparing and approving a review require a relay configured for the paired mailbox audience.

Use a local terminal outside a session. Put the identifiers and timestamp from the request into `source.json`.

```json
{
  "host_id": "example-host",
  "device_id": "example-phone",
  "notification_id": "ntf_example",
  "seen_updated": "2026-12-01T12:00:00.000Z",
  "actions": ["reply"]
}
```

```sh
umask 077
work=$(mktemp -d)
vapor notification paired prepare --stdin < source.json > "$work/review.json"
jq '{locator, form}' "$work/review.json"
```

Check the recipient, timestamp, question, and offered actions. Preparing the same pending review again returns its grant ID. The iPhone cannot read the form until you approve that review.

If you want to share this form with that iPhone, approve the locator.

```sh
jq '.locator' "$work/review.json" > "$work/locator.json"
vapor notification paired approve --stdin < "$work/locator.json"
```

Open `locator.json` on the reviewed iPhone. The phone signs in with its own device identity. A replacement, an expired request, or a changed form can require a new review.

### Find or withdraw a grant

You can find or revoke grants on the host while the phone is offline. If you lost the locator, list the grant IDs, devices, notifications, and stored states. The list omits questions, answers, and credentials.

```sh
jq '{host_id}' source.json | vapor notification paired grants --stdin
```

A page holds up to 64 grants. If it includes `next`, pass its value as `after` alongside `host_id` to get the following page. The host keeps up to 1,024 records. At capacity, it can reuse a withdrawn slot. To free a different slot, select a grant you want to retire and send its `host_id` and `grant_id` to `revoke`. Revoking a grant also removes access to its answer receipt.

```sh
jq '{host_id, grant_id}' "$work/locator.json" | vapor notification paired revoke --stdin
```

The relay admits the phone's request when the current connected host claims it. The host separately checks the local grant and original form when it commits the answer. If the phone is unpaired after that commitment, the relay withholds the receipt and the host retains the completed answer.

An interrupted submission is recovered through the original request's opaque receipt. A status of `applied` belongs to that submission. A status of `already_resolved_elsewhere` omits the other writer's answer. Complete revocation withdraws further form and receipt access. The ordinary notification and Mission checkpoint remain authoritative on the originating host.
