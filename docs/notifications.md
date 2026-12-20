# Answer a question from another terminal

A session asks which release to check. You acknowledge the question on your laptop, but your phone keeps counting it. Vapor counts unanswered requests across the host. Acknowledging one tells Vapor you saw it. Answering it gives the session a decision.

```sh
vapor notification status
vapor notification ls
```

Check the origin before you reply. A declared question has a place to send the answer. For a prompt that Vapor detected in a terminal, open that session and answer there.

## Try a question you can answer yourself

On a test host, open a terminal outside a Vapor session. Use that terminal for the whole exercise. A session can ask a question, but only the person can acknowledge, snooze, or answer it.

Note the starting count. This command opens a notification that can reach the host's connected clients.

```sh
vapor ask 'Which release should I check?' --choice Stable --choice Preview --no-wait
```

`--no-wait` returns a record immediately. Copy its `id` into `question` below. This example uses a made-up ID.

```sh
question=ntf_0123456789abcdef
vapor notification show "$question"
vapor notification ack "$question"
vapor notification status
vapor notification snooze "$question" --for 10m
vapor notification status
vapor notification answer "$question" --choose Stable
vapor notification status
```

On an otherwise empty host the three status calls return these counts.

| After | `needs_you` | What happened |
| --- | ---: | --- |
| Acknowledge | 1 | The host marked the question seen. The asker is waiting. |
| Snooze | 1 | The host hides the question and pauses reminders for ten minutes. You can answer by ID during that time. |
| Answer | 0 | The host saved `Stable` and resolved the question. |

If another terminal answers first, the host keeps that answer. Use `vapor notification show "$question"` to see which answer the host accepted. The [event log](events.md) lets you trace the acknowledgement and answer without copying the question into a second log. You can also [test a trigger against those two events](triggers.md#test-a-trigger-before-enabling-it).

## Records

Each record has a key, a kind, a source, an urgency, a title, and a lifecycle.

| Field | How the host uses it |
| --- | --- |
| Kind | `needs_you` requests a decision. `report` conveys information. `problem` records a failure. |
| Need | A `needs_you` record can ask for `permission`, `question`, `auth`, `limit`, `error`, `handoff`, `review`, `pending`, or `followup`. |
| Origin | `declared` comes from `vapor ask`, `vapor report`, or the API. `detected` comes from a session report. |
| Urgency | `passive`, `active`, or `time_sensitive`. Reports and follow-ups are passive. They appear in the list without delivery or a count. |
| Key | Repeating an unresolved key updates the same record. Each session has its own keys. After resolution, the same key opens a new record. |
| Lifecycle | A record starts `open`. It can become `acknowledged` and ends `resolved`. A resolution has one reason, `answered`, `cleared`, `expired`, `withdrawn`, or `superseded`. |

Reminders continue after acknowledgement unless you snooze or resolve the record. When a snooze expires, an unresolved question returns for delivery. The host counts every unresolved, non-passive `needs_you` record, including snoozed questions.

### Where to answer

A **detected** record means a session reported a permission prompt, question, sign-in, limit, or error. The daemon opens the record before broadcasting the change. Open the session to respond. When the wrapper reports that the need has gone away, the host resolves the record as `cleared`. A pane's blocked status alone cannot tell Vapor that a prompt in another pane is the same question. That requires a shared request ID.

Ending a session normally withdraws its open requests. A [Mission waiting on a private answer](missions.md#choose-where-to-ask-a-question) can keep the exact question its checkpoint names after the pass exits.

For a wrapper approval, look for the sequence number under the wrapper's session ID. The host keeps the first reported answer. If the session closed before the answer arrived, a late answer can correct the withdrawal. After restart, a retained authenticated answer in the event log prevents a repeated report from reopening the approval.

A **declared** record can offer actions. For example, if the daemon cannot renew a Claude Code login due to expire within three days, it opens an `auth` record keyed `claude-login-expiry:<harness-id>`. Choose **Renew sign-in** to [renew that login](harness-sign-in.md).

## Answers

The host keeps an answer on the notification. To wait for it, the asker reads `GET /v2/notifications/<id>/answer?wait=<seconds>` with a whole number from 0 to 60. This mailbox is the only answer path the host accepts when opening a record.

Suppose you pick Stable in one terminal as someone picks Preview in another. The first answer the host saves wins. If Preview wins, your `vapor notification answer` command exits with status 0 and prints `already_resolved_elsewhere` in `disposition`. The result includes the notification `id` and the accepted answer in `resolution`. In this example, `resolution.value` is `Preview`.

In a script, check `disposition` before acting on your choice. When another client won, your choice had no effect. If the open question changed since the version you passed to `--seen`, the command exits with an error. Read the record again before answering.

| What the host received | Result |
| --- | --- |
| An answer to an open question, before its deadline | The host saves the answer and resolves the record. Only this first answer can start a follow-up action |
| A second answer under a new request ID | HTTP 409 with the accepted answer |
| An answer with a stale `seen_updated` timestamp | HTTP 409 with the current record |
| An answer at or after the deadline on an open question | The host records the expiry, even if its timer hasn't run |
| The same writer retries an identical request with the same `request_id` | The host can return the saved response without applying the action again |
| Another writer, record, action, or answer uses that request ID | HTTP 400. The host withholds the first request's details |

### Retrying a reply from the Mac

A local client that sees `local-notification-answer-v1` in `/v2/meta` should keep the host ID, record ID, and exact `updated` timestamp it displayed.

1. Send the chosen action and value or text to `POST /v2/notifications/<id>/answer` with `host_id`, `seen_updated`, and a new `request_id`. The host verifies the local person, displayed version, and action offered on that form.
2. If the reply is lost, read the record again. Retry the same submission with the same ID only while that version is open.
3. If the question changed, show it again. A new answer needs a new request ID.

## Routes

The paths below share the `/v2` prefix and the [web request checks](events.md#requests-from-web-pages). Send writes as JSON from the host over loopback or the daemon's Unix socket. Other listeners refuse writes. Cloud Relay does not forward these routes. A [paired iPhone](#review-one-mailbox-form-for-a-paired-iphone) uses a separate grant.

| Route | Person's token | Session token | Wrapper token |
| --- | --- | --- | --- |
| `GET /notifications`, `/notifications?count_only=1`, `/notifications/<id>`, `/notifications/<id>/answer?wait=` | Yes | Yes | Yes |
| `POST /notifications` (open) | Yes | Own session only | No |
| `POST /notifications/<id>/answer`, `acknowledge`, `snooze` | Yes | No | No |
| `POST /notifications/<id>/resolve` | Yes | May withdraw its own session's request | No |

Any caller who can read this API can see records across sessions. Write scope depends on the credential the caller supplies.

- With `VAPOR_SESSION_TOKEN`, `vapor ask` and `vapor report` use the session's identity. The host supplies the session ID even if the body names another one.
- The wrapper requests the [session token](events.md#tokens) before starting the first client. If the host cannot confirm the session in time, the client can start without a token.
- Without a session token, these commands use the local token and name the session. Opening a declared request this way attributes it to that session. Acknowledgements, snoozes, and resolutions made with the local token are the person's. An answer must also pass the local-person checks. Programs running as the same OS user can read the local credential.

## Delivery

Run `vapor trigger ls` to see the delivery rules. On startup the daemon creates missing built-ins with owner `core`. You can turn one off with `vapor trigger disable` and restore it with `vapor trigger enable`. The API refuses edits, renames, and removal.

| Trigger | Fires on | Delivers to |
| --- | --- | --- |
| `core.needs-you-here` | a declared `needs_you` record opened, or its urgency rose | `present` |
| `core.needs-you-remind` | a reminder of a declared `needs_you` record | `present` |
| `core.problem` | a declared `problem` opened | `mac` |

These triggers act on declared records. Each delivery row identifies a record, surface, device, and round. The opening starts a round, as does each reminder, end of a snooze, or rise in urgency. A delivery attempted during a snooze or against a passive or resolved record is marked suppressed with a reason.

A `present` delivery follows the person's [presence](events.md) on the host. While the person is away, the row names surface `ios`, for a paired phone to pick up. On a call, while sharing the screen, or while another program holds the person's [turn](#take-turns-interrupting-the-person), the row stays on `present` with reason `quiet`, so a surface shows it without sound or focus. Presence never leaves the host: a read from another host sees the surface and no reason.

For an active or time-sensitive `needs_you` request, expect the first reminder five minutes after opening. The interval doubles to a maximum of one hour. Acknowledgement leaves reminders on. A delivery row tells you the host recorded the attempt. Look for `notification.acknowledged` to see whether someone marked the record seen.

## Commands

```text
vapor notification ls [--all] [--session <session>] [--limit <n>]
vapor notification show <id>
vapor notification status
vapor notification form (list | show ID | answer ID) --stdin
vapor notification paired <prepare | approve | grants | revoke> --stdin
vapor notification ack <id>
vapor notification snooze <id> --for <seconds | 10m | 2h | 1d>
vapor notification answer <id> (--choose <option>... | --reply <text> | --action <id>) [--seen <updated>]
vapor notification resolve <id> [--reason withdrawn | expired | superseded | cleared]
vapor ask <question...> [--choice <option>]... [--many] [--body <text>]
          [--wait <seconds> | --no-wait] [--key <key>] [--expires-at <UTC timestamp>]
vapor ask --forum <question...>
vapor report <title...> [--body <text>] [--problem]
```

An ask waits by default. Omit choices to accept text, supply at least two choices for a menu, and add `--many` to allow several answers. Repeating `--key` in the same session finds the open question. Once it resolves, that key opens a new question.

Use `--wait` to bound the command's wait. To set a deadline on the question itself, use `--expires-at` with a UTC timestamp such as `2030-03-15T12:00:00.000Z`. A script that waits should read the JSON response and check the exit code.

| Exit | Meaning |
| ---: | --- |
| 0 | The person answered |
| 2 | The wait ended before the question resolved |
| 3 | The question expired |
| 4 | The asker withdrew or replaced it |
| 5 | The person dismissed it |

Use `vapor ask --forum` to ask the Mission's Forum. `vapor mission ask-question --text` uses Forum during a Mission pass and `vapor ask` elsewhere.

## Take turns interrupting the person

`vapor ask` takes a turn before it puts a question in front of the person, and any program can do the same with `vapor attention`, so only one agent interrupts at a time. The host keeps one line of requests. The holder shows its question or window, then releases the turn, and the next request in line gets it.

```text
vapor attention take --for <window | question | approval> [--urgent] [--now]
                     [--hold <seconds>] [--timeout <seconds>] [--pid <pid>] [--json]
vapor attention release <id> [--json]
vapor attention status [--json]
```

`take` waits for the turn and prints its id and how to show: `front`, `no_focus`, or `behind`. While the person is away, a request waits. On a call or while sharing the screen, the holder shows `behind` without taking focus. While the person watches video, it shows `no_focus`. While the person types, it waits for a pause of 1.5 seconds, at most 8 seconds. `--urgent` moves a request ahead of ordinary ones. Both `--urgent` and `--now` ignore presence and show `front` once the current holder finishes. A turn lasts 120 seconds by default and at most 600. It also ends when the holder's process or session exits, or when a waiting request goes 15 seconds past its last wait without anyone asking about it again. A session can renew or release only its own requests. Outside a session, pass `--pid` for the program that shows the window, or the turn lasts until `--hold` ends.

| Exit | Meaning |
| ---: | --- |
| 0 | The turn is yours |
| 2 | The wait ended first, and the request was withdrawn |
| 4 | The request ended without the turn |

`vapor ask` routes by presence. While the person is away, on a call, or sharing the screen, it opens the question without taking a turn and the delivery follows the rules in [Delivery](#delivery). Otherwise it takes a `question` turn first, keeps it while it waits for the answer, for at most 600 seconds, and releases it at the end. With `--no-wait` it releases the turn as soon as the question is open. If another program keeps the turn for 60 seconds, for the whole `--wait` when that is shorter, or holds it when you pass `--no-wait`, the question opens anyway and is delivered quietly. A reminder delivers it again later. `vapor ask --permission` takes an `approval` turn the same way, waits for it at most half of its time, and keeps the request's deadline.

The routes share the `/v2` prefix and the rules in [Routes](#routes). A wrapper token is refused. With the person's token, a request may name `session` the way a notification does.

| Route | Body or reply |
| --- | --- |
| `GET /attention` | The person's presence, the holder, and the requests waiting |
| `POST /attention` | `{"purpose":"question","urgent":false,"now":false,"hold_secs":120,"wait_secs":30,"pid":123}`, or `{"id":"att_..."}` to ask again about a request, renew its hold, or keep its place |
| `POST /attention/<id>/release` | Ends the request, waiting or held |

`POST /attention` waits up to `wait_secs`, at most 60, and answers with `id`, `purpose`, `state` (`waiting`, `held`, or `ended`), `presentation`, `ahead`, `presence`, `expires_at`, and `ended`.

## Retention

The host keeps notification records locally. Thirty days after a record resolves, the host removes its body, detail, answer text, and any title an agent supplied. It also removes local command request IDs and their saved responses after thirty days. Events carry IDs and states without the text an agent or a person wrote.

A paired iPhone can check whether its answer reached the host after the text expires. The grant keeps the phone's request ID and a fingerprint of the submission so the host can recognize an identical retry. The receipt contains no answer text. Revoke the grant to remove the receipt.

## Review one mailbox form for a paired iPhone

On a paired iPhone, open the session that asked the `needs_you` mailbox question. Choose a question with a declared answer type, such as text or a list of choices. If the question has no session, answer it on the host.

The host owner reviews one request for one signed-in iPhone. The review names the host, device, notification, exact `updated` timestamp, and actions offered on iOS. You need an iPhone build and a relay that support paired mailbox requests.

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

Check the recipient, timestamp, question, and offered actions. A Vapor 0.7.80 host can prepare a review without `form.session_id` or `form.request.answer.kind`. If either is missing, answer on the host.

Preparing the same pending review again returns its grant ID. The iPhone cannot read the form until you approve that review.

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
