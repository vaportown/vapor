# Find a session by what you worked on

Search the titles and chapter summaries on this machine. A query can match a chapter even when the session title says something else.

```sh
vapor search "installer rollback"
vapor sessions
```

Use `vapor search "installer rollback" --project demo` to narrow the JSON results to one project.

Run `vapor` in Rex to open the screen, then press Ctrl+F to search. Tab cycles through all, working, done, and closed sessions, skipping empty lists. With an empty search, press Shift+Tab to switch between Rex order and the latest updates first.

Press Enter on a session to open its pane. Check the client and folder before reopening a closed session. If it has no saved conversation, Vapor starts again with its original prompt.

A session that you start by hand takes its title from the first line of your first request, with keys and passwords removed. Its client’s own title or its first chapter replaces it. A name that you give the session stays.

## Read a local record

```sh
vapor trail list --project demo
vapor trail show "$SESSION_ID"
```

Set `SESSION_ID` to an ID from the list before running the second command. Treat prompts, replies, and attachments as private. Keep them out of bug reports and test fixtures.

## Check automatic summaries

Run `vapor history auto-summaries status` to inspect the setting. Summaries can send conversation text to a model and use subscription capacity. Check the source and model before enabling them. Use `vapor history auto-summaries off` to stop future automatic summaries.
