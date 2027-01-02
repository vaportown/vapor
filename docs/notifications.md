# Answer an agent’s question

An agent can ask you something with `vapor ask` and wait for your answer. You can answer in the pane where it works, under **Needs you** in Vapor, or from another terminal. Vapor takes the first answer and closes the question everywhere.

## Compare alternatives in Home

In terminal Home, open a decision under **Needs you**. Read the recommendation and what choosing it changes. For a decision with pictures, choose **Compare** to see both at the same scale in a Rex pane with graphics enabled. Use ← and → to inspect each image, Enter for both, and Esc for the choices. You can read the text and ask a question without graphics.

Choose **Request info**, write your question, and press Enter. The agent gets your words and the decision stays open. Revised evidence brings it back for an answer. Waiting leaves the choice undecided. A product choice grants no permission to run a command.

An agent can ask for a decision with a stable key.

```sh
vapor ask --decision --key card-order 'What goes first on a narrow card?' \
  --choice Project --choice Outcome --recommend Outcome \
  --consequence 'The result stays visible when the project name is long.' \
  --body 'I will keep the current order while you decide.'
```

Give two to eight choices and recommend one by its label. To attach a pair of local PNG files, add `--before old.png --after new.png`. Each file must fit 2 MiB before and after re-encoding, 2,097,152 pixels, and 4,096 pixels on each side. The host keeps the pair until the decision closes. Exporting the same pixels at the same dimensions keeps the decision’s revision.

On exit 6, read `text` in the JSON response with `info_requested` set to true. Answer the question by revising the body or pictures, then ask with the same key. An identical retry returns the recorded result. Use a different key for a separate decision. From another terminal, read `vapor notification show ID` and include its `updated` value with `--seen` when answering.

If the asking command timed out or disconnected, Vapor can remind the asking session at an empty prompt when the person answers or asks for evidence. The reminder includes the decision ID. Check the key, revision, and resolution in `vapor notification show ID`. Confirm that `info_requested` is true before revising the decision. An agent outside a session can use the same command or retry the original decision.

A Mission can receive your choice after the worker that asked has exited. Only that worker can revise its decision. If it exits while you wait for evidence, Vapor withdraws the decision without choosing an option.

## Check how often Home signals Rex

Press ? on a row or in an empty prompt. After the first alert, the bottom of the keys page shows how many **Needs you** alerts Home sent in this window, how many it would have sent for the same updates without filtering, and how many it grouped. **While away** counts alerts after the terminal reports a loss of focus and before you return. Closing Home discards the counts. They measure status messages to Rex. They cannot tell whether you noticed a message or switched tasks.

Home signals the first question immediately. An ordinary follow-up from the same session can share that alert while the first question stays on the list. Both the time between the two requests and the time between their arrivals in Home must be under 400 ms. Each follow-up uses the first question as its starting point. Both questions stay in **Needs you**. Client forms, permissions, changed questions, decisions, sign-ins, errors, and requests with deadlines keep their alerts. A decision waiting for the agent to supply evidence stays quiet.

Watch for questions that wait longer. **Open at 1 min** compares grouped questions with other routine questions. For example, **1/5 grouped questions** means one of five stayed in the queue for at least a minute after Home first saw it. Home counts a question once it leaves, changes revision, or reaches a minute. The comparison appears once both groups have observations. If a feed gap interrupts an observation, **Timing lost** counts it separately. A question can leave without an answer, and the two groups may differ in difficulty.

To compare grouping intervals against the same arrivals, run the replay from the source tree.

```sh
cargo test --locked -p vapor-home --lib alert_tradeoff -- --nocapture
```

The replay discards intervals that miss an independent alert, then prefers fewer extra alerts and the shortest tied interval. It checks the selected interval on separate cases with simultaneous sessions, a disconnect, a correction, and a request for evidence.

## Answer in the session that asks

Vapor puts the question below the client in the pane that asked it. This works with Claude Code, Codex, Antigravity, and [Grok Build](logins.md#use-grok-build) in Rex, in another terminal, or over SSH. OpenCode can show Vapor questions below its client in Rex.

```text
── ? Question ──────────────────────────────────────── Expand · Ctrl+Q answer ──
     What should the settings page be called?
     Settings    Preferences    Options    Other…    Later
```

1. Press Ctrl+Q to turn to the question. Until then, you can keep typing in the client.
2. Choose an answer with the arrow keys, or type your own words where **Other…** is offered. A draft in the client stays as it is.
3. Press Enter to send the answer, or Esc to return to the client without answering.

To continue in Vapor’s terminal, open **Needs you** and choose **Edit draft…**. For example, if you start typing “After lunch” below a question about timing, the list shows the choices and **Edit draft…**. Choose it to bring “After lunch” and any checked options into the editor. Press Enter to send or Esc to return to the choices.

You can also resume a custom answer in a question that Claude Code, Codex, Antigravity, Grok Build, or OpenCode displays itself. Vapor offers **Edit draft…** when it can verify the question and read the answer. If the client hides part of the form, choose **Open** to finish in that session.

You can click an answer if the client uses the mouse. **Later** folds the question to one row and puts it behind the others under **Needs you**. When no question waits, Ctrl+Q goes to the client again.

Click **Expand** or press Ctrl+Q and then F6 to read a request before you decide. If you see **Show all**, that also opens the full request. Use the arrow keys, Page Up, Page Down, or the wheel to read. You can also click **Next** or **Prev**.

The answers move above the text. To reach them, press Up on the first page or Down on the last. Press Enter to use the highlighted action, or click an action on any page. Esc folds the request. Press Esc again to return to the client.

A mission edit starts with no answer selected. The arrow beside a row of answers shows where the keyboard is. Press Left or Right to choose, then Enter to send. If you came up from the text and the answers wrap, Down returns you to the same page before you choose.

When you review a mission rename, compare the saved title with the proposed title. An older saved title can end in an ellipsis. If the current brief still starts with those words, Vapor shows the full first line separately.

Under **Needs you**, use Left or Right to choose an action while a long request scrolls above it. With **Allow once** highlighted, Enter grants permission once, even if you skipped pages. With no action selected, Enter opens the larger reader.

**Open** on a question brings its session forward with the question ready for your answer. If that conversation went on in another session, **Open** shows that one, and you answer the question in Vapor.

In Grok Build, select a numbered choice under **Needs you** to send the answer. When a question is cut off, choose **Open** to see it in Grok Build. Approve or reject tools in Grok Build.

These rows hold questions that agents send to Vapor, including those that Claude Code and Antigravity ask with their own question tools. If the client shows a prompt itself, Vapor adds no second copy. A named connection keeps its prompts in the client. A pane with fewer than eight rows has no room, so its question waits under **Needs you** alone. To keep all questions out of your panes, run this command.

```sh
vapor settings session-questions off
```

## Read details in a Rex pane

In a session you opened with Vapor, press F6 while the client has the keyboard. If the client uses the mouse, you can also click **Details**.

```text
── ● Working · Review the overnight build ────── app Cdx 3m · F6 Details ──
     Reproduced the previous failure and checked the remaining startup paths.
```

The rows below the client show the latest work with the same project badge and client icon or abbreviation as Home. When an idle pane has a saved answer for the current turn, it previews that answer. **Turn done** means the pane is open for your next request. Home counts the session as **Done** only after Vapor verifies the result and closes the pane.

The reader shows this session’s summary, model, folder, branch, and activity. When available, it also shows quota left, how many agents are working on this login, and the session’s fuel use. In a narrow split, each row gives the time and the amount of fuel used during that interval. You can read the available chapters and work requests. In a mission chat, the reader starts with the mission, its brief, and its weekly fuel use. A worker starts with its own session and assignment. Look under **Workers** for the other sessions, their assignments, and all waiting work. Open **Log** to read the mission history.

- Press Tab or Shift+Tab to move between sections. Left and Right work too.
- Use Up, Down, Page Up, Page Down, Home, End, or the wheel to read. Press Esc or F6 to return to the client.
- At the bottom of the log, press Page Down or click **Older** for the previous entries. At the top, press Page Up or click **Newer** to return. Each page shows up to 12 complete entries.
- If a question arrives, press Ctrl+Q to turn to it. Enter in the session reader sends nothing.

Vapor shows details in interactive Rex panes at least 22 columns wide and eight rows tall. In a named connection, you can check the model, configured payer, and folder. Opening the reader starts no new summary. To give the rows back to the client and keep questions available, run this command.

```sh
vapor settings session-details off
```

## Answer from another terminal

Run `vapor` in Rex to open the screen and answer questions under **Needs you**. On macOS, [Vapor.app](mac-app.md) also delivers macOS Notification Center alerts for **Needs you** items and opens the matching request in the native view when you click a current alert. From a terminal outside every session, use these commands to count and list unanswered requests on this host.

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
