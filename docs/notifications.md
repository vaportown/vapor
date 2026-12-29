# Answer a question from another terminal

Run `vapor` in Rex to open the screen and answer questions under **Needs you**. On macOS, [Vapor.app](mac-app.md) also delivers macOS Notification Center alerts for **Needs you** items and opens the matching session or mission in Rex when clicked. From a terminal outside every session, use these commands to count and list unanswered requests on this host.

```sh
vapor notification status
vapor notification ls
```

A question can hold a password, and so can its answer. So inside a session, `vapor notification` reads only what that session asked.

Check who asked before you reply. Acknowledging a question tells Vapor you saw it. It stays in the count until someone answers it or the request closes. If you cannot see the choices for a terminal prompt, open its pane and answer there. A panel that you opened in Claude Code, such as `/btw` or `/config`, can hold the session too. It keeps the keyboard, and work that finishes behind it waits. The item then names the panel and, when Vapor can tell that you opened it, asks you to press Esc in that pane. In `/config`, the first Esc leaves the search field and the second one closes the panel. If a permission request waits behind the panel, the item shows the request, and its choices appear in the pane once you close the panel. If Claude Code opens a dialog of its own without saying why, the item shows the title of that dialog when Vapor can read it.

## Try a question you can answer yourself

On a test host, open a terminal outside a Vapor session. Use that terminal for the whole exercise. A session can ask a question, but only the person can acknowledge, snooze, or answer it.

Note the starting count. This command also puts the question under **Needs you** on every open Vapor screen of this host.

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
| Snooze | 1 | The host puts the question after everything else for ten minutes. You can answer it during that time. |
| Answer | 0 | The host saved `Stable` and resolved the question. |

If another terminal answers first, the host keeps that answer. Use `vapor notification show "$question"` to see which answer the host accepted. The [event log](events.md) lets you trace the acknowledgement and answer without copying the question into a second log.
