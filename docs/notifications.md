# Notifications

A notification is one record on this host's daemon: something that needs you, a report, or a problem. Every surface reads the same records and the same needs-you count.

## Records

Each record has a key, a kind, where it came from, how urgent it is, a title, and a lifecycle.

- **Kind.** `needs_you` waits on you; `report` tells you something; `problem` names something that went wrong.
- **Need.** A `needs_you` record says what it needs: `permission`, `question`, `auth`, `limit`, `error`, `handoff`, `review`, `pending`, or `followup`.
- **Origin.** `declared` when an agent or a person asked through `vapor ask`, `vapor report`, or the route; `detected` when Vapor saw it in what the session reported.
- **Urgency.** `passive`, `active`, or `time_sensitive`. A report and a follow-up are passive: they are listed and never counted or delivered.
- **Key.** While a record is unresolved, no other unresolved record has its key, so a need reported again updates the record it opened.
- **Lifecycle.** `open`, then `acknowledged` if you acknowledge it, then `resolved` with a reason: `answered`, `cleared`, `expired`, `withdrawn`, or `superseded`. Acknowledging keeps the record open and stops its reminders. A snooze hides the record until its time, then it returns and is delivered again. A resolved record does not change.

When a session reports that it waits on a permission, a question, a sign-in, a usage limit, or an error, the daemon opens a `detected` record in the same call that applies the report, before the change is broadcast. When the session reports the need is gone, because you answered in the terminal, the record resolves as `cleared`. When the session ends, its records are withdrawn. A detected record offers only "open the session": Vapor does not answer a prompt it saw on a terminal.

The needs-you count is the number of unresolved, non-passive `needs_you` records that are not snoozed, from one query.

## Answers

An answer applies once. The first answer resolves the record; a second, from any surface, is refused with `409` and the answer that applied. An answer may name the version it saw (`seen_updated`); if the record changed after that version, the answer is refused with `409` and the current record. Repeating a request with the same `request_id` returns the first response.

This version delivers answers by mailbox: the answer waits on the record, and the asker reads it with `GET /v2/notifications/<id>/answer?wait=<seconds>`. A record that asks for another answer path is refused when it is opened.

## Routes

All routes are under `/v2` and behind the same page guard as the rest of `/v2`: a request with an `Origin` header, a `Sec-Fetch-Site` other than `none`, or a `Host` that is not the listener's own address is refused, and a write must be `application/json` with a token.

| Route | Person's token | Session token | Wrapper token |
| --- | --- | --- | --- |
| `GET /notifications`, `/notifications/count`, `/notifications/<id>`, `/notifications/<id>/answer?wait=` | yes | yes | yes |
| `POST /notifications` (open) | yes | yes, for its own session | no |
| `POST /notifications/<id>/answer`, `acknowledge`, `snooze` | yes | no | no |
| `POST /notifications/<id>/resolve` | yes | `withdrawn` only, for what its own session asked | no |

Notification writes are accepted only through a loopback listener or the daemon's socket. Through Cloud Relay none of these routes is forwarded, and a listener on another interface refuses every notification write.

## Delivery

Delivery rules are triggers. The daemon writes these built-in triggers once, with owner `core`; `vapor trigger ls` lists them and `vapor trigger disable` switches one off:

| Trigger | Fires on | Delivers to |
| --- | --- | --- |
| `core.needs-you-here` | a declared `needs_you` record opened, or its urgency rose | `present` |
| `core.needs-you-remind` | a reminder of a declared `needs_you` record | `present` |
| `core.problem` | a declared `problem` opened | `mac` |
| `core.mission-needs-you` | a declared `needs_you` record of a Mission opened | `manager` |

Each fires only on a `declared` record. A delivery is one row per record, surface, and round; a round is the opening, then each reminder or ended snooze. A delivery to a record that is resolved, passive, snoozed, or acknowledged, or to `manager` for a record with no Mission, is written as suppressed with the reason. Reminders come 5 minutes after opening, then doubling to at most an hour, until the record is acknowledged or resolved.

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

`vapor ask` waits for the answer and prints it; `--forum` asks the Mission's Forum, as `vapor mission ask-question --text` does.

## Retention

Records stay on this host and are not synced. Thirty days after a record resolves, its body and detail are cleared and the request ids that changed it are forgotten.
