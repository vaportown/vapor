# Find a session by what you worked on

Search the titles and chapter summaries on this machine. A query can match a chapter even when the session title says something else.

```sh
vapor search "installer rollback"
vapor sessions
```

Use `vapor search "installer rollback" --project demo` to narrow the JSON results to one project.

Run `vapor` in Rex. When Home opens, sessions that need you come first, followed by **Done**, **Idle**, **Landing**, and **Working**. Within each status, projects appear alphabetically, with the earliest start first in each project.

Vapor uses a leading `[project]` tag, then the repository name, then the launch folder to group sessions. A badge inferred from other words in the title doesn't move the row. New sessions join the end of the list. A session keeps its place when a turn ends or work starts again. A session that asks for input moves up until you answer. Your tabs in Rex keep their order.

Press Ctrl+F to search, or `/` while a session has the highlight. Search puts the best match first. Press Esc to clear the search.

At an empty prompt, press Up to bring back a prompt that you sent from this screen. Up again goes further back, and Down returns to newer ones and to the empty prompt. Enter starts it with the model in the heading.

An idle session keeps its pane open. **Landing** means Vapor is watching a pull request. When **Close finished sessions** is on, Vapor can close a background pane after it verifies that the work is complete. Select a **Done** session to read the final answer. Press Ctrl+A to archive it in **Closed** or Ctrl+R to reopen it in Rex.

Tap a live session or press Enter to read the latest answer. Scroll with the wheel, Page Up, or Page Down. Tab switches between the answer, history, and activity. Press Esc to go back. Each session keeps its draft until you close Vapor.

Answers, updates, and summaries show Markdown in the terminal, menu bar, and app window. Code blocks keep their contents. A GitHub pull request shows its number, and a long web address can show just the site and part of the path.

Click an underlined link to see its full address. From the reader, Ctrl+P shows the first link on screen. Tab and Shift+Tab move between links. Press Enter to open the address, Ctrl+C to copy it, or Esc to return to your draft. Vapor contacts no site when it draws a link.

Type a reply and press Enter. At an idle prompt, the agent receives it on its next poll. While the agent works, Enter queues the reply for the next turn. Choose **Steer** to change the current Codex turn when it offers that action. Choose **Review request** to answer a pending question under **Needs you**.

Use one line of up to 500 UTF-8 bytes. Press Ctrl+R to open the pane in Rex for longer messages, commands, or text containing `@`. If delivery is uncertain, choose **Check** to look up the same message before writing another one.

Select the closed sessions row at the end of the list to browse past sessions. Press Ctrl+F to open the full list if the row is out of view. If a session has no saved conversation, select it and press Enter to put its request back in the prompt. Check the request, client, and folder before pressing Enter again to start it. `vapor sessions resume <id>` requires a saved conversation.

Vapor shortens your first request on this machine while the client works. The client can supply a title too. With **Summarize sessions** on, the first available chapter title replaces that draft. Follow-ups update the summary and keep the session title until a new chapter starts. A name you give the pane in Rex stays.

## Read replies across sessions

Press F6 in terminal Home or choose **Replies** beside **Sessions**. If an earlier check failed and a later one passed in the same session, both replies appear with the requests that produced them. An incoming question stays in **Needs you**.

- Press ↑ or ↓ to select a request and Enter to open the answer. Esc returns to the list. In an open answer, press S to visit its session when available.
- Press M to mark one reply read or unread. Opening the list leaves every mark alone. Opening an answer marks that revision read when it appears. These marks belong to Home on this machine. Reading in another client leaves them alone.
- Press U to switch between unread and all replies on this page. Use → for older replies, ← for newer ones, and R to refresh from the newest. Incoming messages leave your selection in place.

Replies reads up to 128 completed exchanges from each of 32 recent personal conversations on this host, 24 replies per page. This can include closed sessions. Missions and sessions on a named connection stay out. A partial history notice means some records were out of reach or outside these limits. If a record changes or disappears before you open it, refresh the list. Vapor stores the read mark separately from the client’s transcript.

## Read a local record

```sh
vapor trail list --project demo
vapor trail show "$SESSION_ID"
```

Set `SESSION_ID` to an ID from the list before running the second command. Treat prompts, replies, and attachments as private. Keep them out of bug reports and test fixtures.

## Check automatic summaries

[Summarize sessions](settings.md) lets a model read conversation text to write titles and chapters. Vapor waits for your choice on the first run. Run `vapor history auto-summaries status` to check the source, model, and usage budget.

An earlier `--source all` choice covers Claude Code, Codex, and Antigravity. To include Grok sessions, review the notice in [Settings](settings.md) or use `--source including-grok` when you set the daily and per-turn limits. A new grant starts with the new selection.

To stop future summaries, run `vapor settings summarize-sessions off`. You can still search earlier summaries and find new sessions by title.
