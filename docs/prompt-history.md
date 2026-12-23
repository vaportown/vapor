# Find a session by what you worked on

Search the titles and chapter summaries on this machine. A query can match a chapter even when the session title says something else.

```sh
vapor search "installer rollback"
vapor sessions
```

Use `vapor search "installer rollback" --project demo` to narrow the JSON results to one project. In the Rex screen, open **Sessions** and choose the matching pane. For a closed conversation, check the client and folder before resuming it.

## Read a local record

```sh
vapor trail list --project demo
vapor trail show "$SESSION_ID"
```

Set `SESSION_ID` to an ID from the list before running the second command. Treat prompts, replies, and attachments as private. Keep them out of bug reports and test fixtures.

## Check automatic summaries

Run `vapor history auto-summaries status` to inspect the setting. Summaries can send conversation text to a model and use subscription capacity. Review the source, model, and spending limits before enabling them. Use `vapor history auto-summaries off` to stop future automatic summaries.
