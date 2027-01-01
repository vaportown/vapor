# Changelog

The [release page](https://github.com/vaportown/vapor/releases) describes the versions before 0.8.0.

## 0.8.28 (prerelease)

- **Keep your draft when you switch views.** On Mac, open the window from the menu bar and switch back with Command+Tab. Select, paste, and undo in the prompt. Command+Return moves the same draft between the menu bar and the window.
- **Fit more sessions on the screen.** Prompts and replies use proportional text. Session details use smaller type. Adjust row spacing and text size separately in the overview.
- **Open Vapor from Applications on Linux.** Run `vapor desktop --install-launcher` once in your own terminal to add the launcher and icon for your account.
- **Find a session without leaving the reader.** Press Command+K on Mac or Ctrl+K on Linux. Type a title or folder from the current results. Switch between the latest answer and activity, find text in the reader, and copy one block.
- **Review before sending.** Choose a request in Needs you. Read the full text before confirming an answer. For an agent already at work, you can queue a reply or review a change to the current turn.
- **Check a mission’s progress.** Read new reports, see why a mission is waiting, and check when Vapor will look again. You can also read a worker’s latest answer. A worker that has run out of quota shows **Waiting for usage**.
- **Plan around usage limits.** See how much quota remains and when Vapor last checked it. In the terminal, open a session or mission to see its fuel use over time. The last session chart stays visible until a refresh finishes.
- **Work from the terminal or the window.** The two views share Home, including search, draft history, and review checks. Blood now drives the order of work, terminal updates, and notification decisions in release builds.
- **Catch up after a break.** The rows below a session show its latest work or saved answer. Delayed messages from other sessions can share one notice. Messages you send stay separate.
- **Answer in Needs you.** See the available answers as soon as you select a request. Scroll through long questions with the mouse wheel or Page Up and Page Down. Review a command or file change in full before you decide.
- **Refine a session search.** Home reuses the text of unchanged rows as you type. Clearing the filter releases the saved text.
- **Use spare weekly quota.** In the last two days before a reset, a mission manager can propose one extra task. Vapor checks expected demand and the mission’s worker limit before anyone starts.
- **Finish signing in.** In Needs you, choose **Open browser** to return to a pending Claude renewal or Antigravity switch. Check the time left or cancel the sign-in from the same row.
- **Resume an answer in Needs you.** Choose **Edit draft…** to finish a custom Codex reply. When you come back to a question with an **Other** draft, press Enter to edit it. Press Enter in the field or choose **Send** to submit.
- **Keep your session list width on Linux.** Drag the divider to give the reader more room. When you narrow the window and widen it again, Vapor restores your choice.
- **Read the latest result first.** Open a session or mission in Home to see a waiting decision, current work, or the most recent outcome at the top of the reader.
- **Run Grok 5 Beta in Grok Build.** Sign in with a supported subscription using `vapor harness login grok`. Choose **Grok 5 Beta** in Home or run `vapor grok --effort high`.
- **Keep the first session in view.** Scrolling over an empty column in the terminal leaves the list at the top when sessions arrive.
- **Check the current pane in Rex.** Press F6 at the client to open the session summary and mission details. With a question focused, F6 expands the request.
- **Coordinate changes in Vapor Field.** Reserve several files together and follow changes to them. Use `vapor field status --file src/upload.rs --file tests/upload.rs` to check both files.
- **Recover a switch between logins.** Vapor gives Codex time to redraw its editor before sending a handoff. If you start typing, you control when to send. Antigravity gets more time to verify a sign-in before Vapor saves a new default.

## 0.8.27 (prerelease)

- **Reach the choices above a question.** In Needs you or below a session, open Show all and press Up on the first page. If the choices wrap, Up reaches the row closest to the text. Down takes you back to the same page. You can still press Down on the last page to reach the choices.
- **Review a mission edit before choosing.** Up moves focus to the choices without selecting Allow once. Press Left or Right to choose an answer. Moving the highlight sends nothing. Before you approve a long command or a file change, every line must still appear on screen.
- **Reach the buttons below a Qt preview.** In apps that use Vapor’s Qt panel, press Down at the bottom of a question or reply. Press Up on a button to return to where you were reading.

## 0.8.26 (prerelease)

- **Open Settings with F4.** Home shows a single Settings button beside Add a login. When that row is out of view, look in the footer.
- **See what the Usage chart measures.** The curve forecasts how much quota your eligible logins have left together. The model, effort, and login for your next prompt stay above the draft. Press Tab to see the full model name.
- **Answer an agent in the same pane.** Press Ctrl+Q or click the question at the bottom of the pane. You can also answer in Needs you. Answering in either place closes the question in both.
- **Read queued Codex questions in Needs you.** While Codex works, Vapor shows the questions together when it can read the whole group. Otherwise, it shows the count. Choose Show question to answer.
- **Let the manager recover a mission after Rex restarts.** The manager reopens the sessions it needs. Vapor closes a failed worker's pane when it can confirm that it opened the pane in that group and the program has ended.
- **Keep the mission database locked during a write.** A worker can now check its mission as it starts without releasing the service's lock on the database.
- **Check an unclaimed handoff.** Send the message with `--mode main --expect-reply`. If nobody claims it within 30 minutes, Vapor can alert the sender. Run `vapor msg status MESSAGE_ID` to check delivery.
- **Keep your session if Codex misses a handoff.** When switching to a Codex editor that supports bracketed paste, Vapor waits for the draft or a matching paste count before releasing the original session.
- **See why a passing pull request is waiting.** `vapor land` can name the draft, hold, or review that still blocks the merge.
- **Keep pending input when work resumes.** Vapor checks follow-ups against the request you sent and waits while you are typing.
- **Sign in to the right Claude profile.** Choose Open Claude in the reset warning to open the matching Vapor Browser profile. After signing in, open the login in Usage and choose Read again.
- **Check automatic worktree cleanup.** With Shepherd on, Vapor can remove one merged worktree per hour from ended sessions after seven idle days. It keeps branches, session history, and copies with changes or extra files. Run `vapor shepherd reclaim --status` in your own terminal to check, or `vapor shepherd reclaim --worktrees --pause` to pause automatic removal.

## 0.8.25 (prerelease)

- **Tell whether a mission can keep working.** Run `vapor mission show ID` while a question is open. The status tells you whether the mission is active or paused. An active mission can check again while it waits for your answer.
- **Keep a mission moving when reports arrive together.** After two interruptions from another mission, the manager can finish reading the entries it started with. It checks later messages on the next turn. An unread message from another mission blocks a final answer and its actions.
- **Check a result after an interruption.** Vapor reads the saved position and any later reports before another mission can use the result. You can answer unrelated questions while that check runs.
- **Check whether a message arrived.** Run `vapor msg status MESSAGE_ID` with the ID from `vapor msg send` or `vapor msg reply`. A queued message is waiting for delivery.
- **Keep your draft if a session cannot start.** Open the model list while Vapor starts a session. If the start fails, the draft stays visible. If you mistype a name after `/model` or `/effort`, Vapor keeps the prompt so you can edit it.
- **Return to the main chat after a side question.** When Codex opens a tab for an answer, Vapor returns the keyboard to the main chat. It leaves the keyboard alone if you typed in the meantime or changed the relevant shortcuts.
- **Choose which subscription to try first.** Open Settings (F4), then New sessions (N). Paid fallback through OpenCode starts off. Only you can turn it on.
- **Open more screens with less work.** Home reads sessions once for all open screens. If a reading takes longer, Home waits longer before the next one.
- **See what keeps a pull request from merging.** `vapor land` keeps a conflict visible until GitHub confirms the branch can merge. If a check fails on the merged commit, Vapor names the check.

## 0.8.24 (prerelease)

- **Resume a mission after a scheduled report.** Run `vapor mission show ID` to see why it paused. For an automatic pause, use the resume command it prints to keep the brief, schedule, and separate stop limits. A manual pause stays in effect until you resume the mission.
- **See what remains after an audit.** Run `vapor mission show ID --json` to see the findings and which mission owns each repair. A report can finish with repairs open. A repair mission stays open until it accounts for its findings.
- **Find the worker's report.** When a worker reports a problem, the reason the mission woke names the log entry. For four or more reports, it gives the count and points to the latest entry.
- **Find Shepherd's missions faster.** Home uses the index to find them. Earlier versions searched the entire mission log at each refresh.
- **See when a pull request leaves the merge queue.** Vapor reports the missing entry and checks again when the watch resumes. A watch for check results alone cannot authorize a merge.
- **Shorten the interruption during a Mac update.** The service can start the new version in its own process. Starting it through macOS could leave a ten-second gap.
- **Keep reading a mission through a service update.** In a session or an open log stream, Vapor retries a refused connection to the local service for up to 15 seconds. It leaves edits and requests with an uncertain outcome alone.
- **Continue a conversation while a job runs.** When Claude Code finishes its turn and the editor is empty, Vapor can deliver a queued message even if a background job is running. If the screen leaves delivery uncertain, Vapor waits for confirmation before sending again.
- **Preview unused build caches.** In your own terminal, run `vapor shepherd reclaim --dry-run` at the root of a Git checkout. The preview lists paths, estimated sizes, and reasons for skipping a cache. Cleanup starts off on each machine.
- **Choose Kimi K3.1 Pro for OpenCode.** Vapor suggests it for new work. Reopening a saved draft keeps the model you chose.
- **See which turn failed.** Trail 0.6.24 records Claude Code API errors as failures and ignores late Codex replies that name a different turn. Before syncing a shared index, run `vapor trail --version` on every host. Wait for each to report Trail 0.6.24 or later and let older sessions and daemons finish. Older readers refuse to sync sources after the first upgrade.

## 0.8.23 (prerelease)

- **Copy text from the screen.** Drag over an answer, a mission, a row of a list, or the keys under `?`. Vapor copies the words when you let go, and a command or path that needed several rows arrives as one line. Rex and other terminals that let programs set the clipboard take the copy. In any terminal, Ctrl+Y puts it into one of Vapor's inputs. A click counts when the button goes up, so you can slide off a button that you didn't mean.
- **Copy and paste in the Mac window as in other apps.** Drag to select there, and Command+C, Command+X, Command+A, and Command+Z work in every input. What you copy or cut reaches the clipboard of your Mac. This needs [Vapor.app](docs/mac-app.md) built from this version.
- **Answer Claude Code's question on Home, however long it waits.** After 270 seconds, Claude Code asks the question again in its own pane. Home used to show only a short report then, so you had to open the session. Now it keeps the question and a button for each choice. You still open the session for several questions in one dialog, a question that takes more than one answer, or a dialog that is taller than the terminal. If a question is open when you update, answer it in the session. The session moves to 0.8.23 once that turn is done.
- **Start a mission's worker while Vapor is busy.** Right before a worker's pane opens, Vapor checks that the mission may still start it. While Vapor was saving a lot, that check could run out of time. It now goes ahead of most writes that are waiting. A single write of more than five seconds can still hold it up.

## 0.8.22 (prerelease)

- **Select and edit text in every input.** Drag over your prompt, a reply, or the search, or press Shift with an arrow key. Ctrl+C copies, Ctrl+X cuts, and Ctrl+Y puts back what you cut. Ctrl+A goes to the start of the line, and a second Ctrl+A selects everything. Ctrl+K cuts to the end of the line and puts the text on your clipboard. Rex and other terminals that let programs set the clipboard take what you copy or cut. In [Vapor.app](docs/mac-app.md), dragging doesn't select yet, and a copy stays inside Vapor, where Ctrl+Y puts it into any input.
- **Copy from the Linux window.** What you copy or cut in `vapor desktop` reaches the clipboard, so you can paste it in another program while the window is open. After the update, close an open window and run `vapor desktop` again.
- **Keep your draft while you pick a model.** In the list of models, Enter takes the highlighted one and leaves your draft in the prompt. The next Enter sends it. In 0.8.21 the first Enter started the session. Enter on an unfinished `@` name, `/model`, or `/effort` keeps the draft too, and Ctrl+C closes an open list before it clears your text.
- **Read what holds a session.** Claude Code can wait behind a panel such as `/config`, `/model`, or `/btw`. Needs you then names the panel and, when Vapor can tell that you opened it, asks you to press Esc in that session. For another dialog that Claude Code reports without words, it shows the title. A question that Claude Code asks in its pane appears with its text and choices. If a panel is open when you update, press Esc there, and the session moves to 0.8.22.
- **Hear from Claude Code in every terminal.** Outside Rex, Claude Code could stay silent about its status for a whole session. Needs you then missed a dialog that waited behind an open panel. Claude Code asks once, at its start, whether anything reads its status. Vapor now answers before the terminal sees the question. A session that is silent already stays so until Claude Code starts there again.
- **Move on from a usage limit while you watch an agent.** With the cursor in Claude Code's list of agents, a session at its limit moves to another login if nothing is typed in its editor. Earlier versions waited until you pressed Esc. If you go to the list after the limit, the session moves a minute after your last key.
- **Stop paid usage without stopping an agent.** At a full login, Claude Code can go on with paid credits, and Vapor stops that turn with Esc. With an agent's transcript open, Esc can stop the agent instead, so the paid turn goes on until you return to the main conversation. A turn that you chose to pay for can go on while you look at an agent or write a draft.
- **Go on in the same conversation when an agent was cut off.** After a move at a usage limit, Claude Code is busy for a moment to note which agent was cut off. Vapor could misread that moment. It then started a new conversation with a handoff note, or left “Continue the interrupted turn…” unsent in the editor. Now it waits for that moment to pass.
- **See when a login can take work and when quota refills.** Under **Usage**, the times for a pause, the next login that is back, and the next refill stand apart. The chart looks up to seven days ahead and draws each refill at its own time.
- **Keep awake through an update.** Keep awake (F12) and, on a Mac, Keep unlocked (Shift+F12) stay as you left them when Vapor updates or restarts. The update to this version turns them off one last time. Turn them on again after it.
- **Keep a long history without a busy processor.** Every hour, Vapor's service looks for old reports and events. With millions of reports, that could keep a processor core busy for hours, and the event log refused some entries. In a test with 3.5 million reports, the same search took less than two minutes.
- **Ask a finished mission another question.** While the mission's chat works on your follow-up, its result leaves Needs you, and **Archive** on an older screen changes nothing. The result returns with its date when the chat is done, unless newer work replaces it.
- **Start no worker after a mission's deadline.** Vapor checks the `--until` time again right before it opens a pane for a worker. If that check fails for a moment, Vapor repeats it once.
- **Give each instruction to a worker once.** When a worker's pane reopened after a timeout, it could get the same instruction from its inbox and as its first prompt. Vapor now keeps the receipt of the first delivery.
- **See which check asks for action.** A check on GitHub can end by asking for something, such as a missing sign-off. Vapor used to say that GitHub was holding a workflow, so an agent could wait for an approval that nobody could give. `vapor land` and Shepherd now name the check and say what to do. A merge that you requested goes ahead once no check asks and the required ones have passed.
- **Read landing sessions without flicker.** Their words stay still, and a gray light passes behind them. The light rests with reduced motion and while you work in another pane.

## 0.8.21 (prerelease)

- **See how long your logins last together.** The color-coded usage chart is back at almost every window size. It stands beside the logins where the panel is wide enough, above them in a narrower one, and in one row of a low window. Open the panel to see every login. The chart then takes the rows that they leave.
- **Read what comes next for each login.** Its row can say `empty ~Sat 11am`, `lasts to Sun`, `back Mon 7pm`, or `next up`. These words replace the percentage, the forecast, and the reset. Select a login to see its percentage in the last row of the screen.
- **Keep your rates and forecast when you update.** 0.8.19 started each login’s readings again, so the rates, the forecast, and the chart were blank for about three hours. Vapor now keeps the readings from before an update.
- **Keep a login’s rate when its five hours are full.** Claude can leave a full five-hour limit out of its report. Vapor took that for a change of plan and measured the login’s rate from the beginning. Now it keeps measuring.
- **Tell an open dialog from a question.** Some clients report an open dialog and don’t say what it asks. Needs you marks it with `▣` as a session prompt, no longer as a question or a permission request. Choose **Open** to answer it in the session.
- **Answer only what is still open.** When a session closes, changes its login, or loses its connection, the buttons of its question or permission request disappear. A request that returns with the connection brings no second alert.
- **Archive a mission by its latest result.** When a worker resumes, or its task changes after the mission reported a result, that result leaves Needs you. **Archive** refuses a result that is out of date.
- **Let the mission chat finish first.** A mission with `--until-done`, `--until`, or `--max-checks` pauses when the manager marks the brief complete. If the mission chat is working or asks you something, Vapor waits for it before it pauses the mission and posts the result. The result now says “Mission paused. The manager marked the brief complete.” A message that you send the manager with `vapor mission log` withdraws an earlier result. The mission stays paused until you resume it.
- **See more of a request in Needs you.** The highlighted request uses the free rows above Usage. If a long request fits there, **Show actions** opens its answers. If it doesn’t, **Show all** opens the whole text.
- **Hear the current state of a pull request.** While a session works, its pull request can pass another review, leave the merge queue, or merge. At its next prompt, the session hears the latest result once. Vapor could ask for a review that was already done, or tell you to take a pull request out of a queue that it had left.

## 0.8.20 (prerelease)

- **Keep Claude Code working when another session asks it something.** Questions and replies from other sessions arrive as ordinary messages, also during a turn. Claude Code can move a running command to the background to read one sooner. The command keeps running. Vapor used to type these messages as `/btw`. That opened a side panel, held back everything after the current turn until someone pressed Esc, and kept the question out of the conversation.
- **See which key closes a side panel.** If you open `/btw` in Claude Code and work waits behind it, Needs you asks you to press Esc in that session. If a side panel is open when you update, press Esc there, and the session moves to 0.8.20.
- **Read the question first in Needs you.** The question and its answers come before the agent's latest message. Choose **Read message** to read a long one in full, and press Esc to return. If Vapor can't read what a client asks, Needs you says so and can show a possible question from that message.
- **Read an agent's transcript without side effects.** While one is open in Claude Code, Vapor types no message for the session, so the agent gets none of them. Messages arrive when you return to the main conversation. A question or reply from another session expires after two minutes. With the cursor in that agent's editor, the session can also move to another login at a usage limit.
- **Tell Landing, Idle, and Done apart.** A session whose turn ended is Idle, and its pane stays open. Earlier versions called it done. Landing means that Vapor watches a pull request for it. Done appears after **Close finished sessions** closes a pane. Open a Done session to read the last answer from the saved conversation. There, Ctrl+A archives it, and Ctrl+R reopens it in Rex.
- **Archive an idle session without leaving Vapor.** Open an Idle session, then tap **Archive** or press Ctrl+A to close its Rex pane. A draft, a running command, or an open watch can keep the pane open. Reopen the session from Closed. OpenCode sessions don't offer this.
- **Find the steps that a reply left open.** When a reply lists unfinished steps, `vapor work` can keep up to six of them with the session. This covers Claude Code, Codex, Antigravity, and OpenCode. A suggestion grants no permission.
- **Keep your request through an interruption.** In Claude Code, Codex, and Antigravity, a merge notice or a message from another session can interrupt the review of an answer. With **Continue incomplete turns** on, Vapor then checks your original request together with the replies.
- **Close finished sessions in the background.** This starts off. With **Close finished sessions** on, Vapor can close the background Rex pane of a new Claude Code, Codex, or Antigravity session that you started in Vapor. The final answer has to begin with a sentence such as “All requested work is complete.” A model reviews the exchange, and the prompt has to stay empty for a minute. A draft, open work, or a pull request watch keeps the pane open. This needs **Continue incomplete turns**, which is on unless you turned it off.
- **Get fewer questions about credentials.** When a session's own credentials show up in a worker's output, the mission's manager lets the worker go on, because they work only in that session's programs and only while it runs. For any other credential, it asks you to replace it if others can read the value.
- **Recover old mission reports that an update couldn't save.** Missions from before 0.8.0 could write reports in Vapor Forum, and the update saves each thread as a file. If Vapor couldn't write that file, it tries again each time its service starts, and the mission's log links the result. Reports that you edited or deleted after they were saved stay that way.
- **Share one preference with all your logins.** With `vapor guidance`, a session reads one instruction per topic, and an instruction for its project wins over a global one. Run `vapor guidance --for LOGIN` to preview what a login reads. A login that you keep separate reads none.
- **Say once that a session may push.** If you already allowed a session to push or to open a draft, `vapor land preference` tells it to go on without asking again. A stopping point that you saved comes first.

## 0.8.19 (prerelease)

- **Ask where a project lives without switching folders.** In Home, “Where did I put the Orchard checkout?” keeps your current folder. “Fix the path parser in Orchard” can select a trusted Orchard checkout.
- **Recall a prompt without repeating a folder switch.** Press Esc to undo an automatic folder choice. After you start the session, press Up in an empty prompt to recall it. Home keeps your folder until you edit the text.
- **Navigate wrapped choices in Home.** Up and Down move to the nearest choice in the row above or below. Left and Right follow the choices in order.
- **Browse sessions and missions as cards.** The two lists scroll separately. Press Enter on a mission to read its brief, sessions, and log. Select **Open chat** to enter the chat.
- **Choose a model for each client.** In Settings, open **New sessions** to save a subscription model for Codex, Claude Code, and Antigravity. A new `vapor claude` or `vapor agy` session starts with it. With nothing saved, Vapor picks Opus for Claude Code and Neon for Antigravity at the highest effort. For that session, this replaces the model and effort you set in the client and can use more of your plan. Run `vapor settings model-quality balanced` for medium effort, or add a client option such as `--model` to keep your own choice.
- **Review OpenRouter costs before starting a session.** Home shows the model, folder, costs, and permissions before Enter can start paid work.
- **Finish an interrupted OpenCode step without another prompt.** OpenCode can retry a step that a provider interrupts before a tool runs. A paid retry can cost extra. Vapor checks the receipt and your allowance first, and allows at most one for each step. To turn retries off, clear **Continue incomplete turns** in Settings, or start one session with `vapor opencode --no-auto-continue`.
- **Choose a replacement for DeepSeek Flash.** Vapor no longer starts DeepSeek Flash for coding. When you name OpenCode in Home, Kimi K3 comes first. Check its costs before you press Enter. A mission limited to DeepSeek Flash starts no workers until you choose another model.
- **Let a mission check scheduled results.** With `--until-done`, `--until`, or `--max-checks`, each result from a scheduled worker wakes the manager to compare it with the brief. Each check uses your plan’s allowance, and a mission makes at most six an hour. A check that leaves the brief unfinished counts toward `--max-checks`. Missions you already started with one of these options do this too.
- **Keep disk space free when a mission creates a worktree.** Shepherd is on by default. While it is, a new Git worktree must leave 10% of the volume free, up to 64 GiB. Otherwise the worker waits and retries. Workers can reuse a worktree while space is low. To choose your own reserve and hear when space falls below it, run `vapor shepherd watch --dir ~ --reserve 20GiB --recover 30GiB` outside a session. A watch you already run on that volume sets the reserve too. After space falls below it, new worktrees wait until two readings in a row reach `--recover`.
- **Hear about a GitHub workflow that needs approval.** GitHub can hold a fork’s workflow before its first check appears. `vapor land` and Shepherd report `action_required` and keep watching the commit. With `--wait`, the command exits with status 1. Vapor requests no merge while the workflow is held. Inspect it on GitHub before you approve it.
- **Check which local models fit.** Run `vapor local models --json` to inspect Ollama, installed models, memory, and free disk space before downloading weights.
- **Get a fresh forecast after a plan change.** When a client reports a new plan, Vapor starts measuring that login’s usage rate again.
- **Keep tabs in your preferred order.** Arrange tabs in Rex. Changes to session status leave the tabs in place.
- **Spot new output in Home.** With motion enabled, fresh output can highlight the selected session title.
- **Find sessions stalled at a usage limit.** With switching on, Shepherd can flag an idle session with `stalled_limit`. Vapor can retry a Codex switch when a late command result follows a usage limit.

## 0.8.18 (prerelease)

- **Wait for a specific GitHub Actions attempt.** Add `@2` to a run ID in a session monitor or a [mission wait](docs/missions.md#wait-for-one-result-and-keep-other-work-moving). Keep other work running while you wait.
- **Combine checks in a mission.** Watch files, Git refs, releases, project activity, signals, and timers. Require a sustained condition, allow time for changes to settle, or wake on a missing heartbeat. Inspect the rules with `vapor mission show ID --json`.
- **Keep a service healthy.** Use `--maintain` to keep checking after a repair. The manager can revise waits within the plan, record evidence per objective, and investigate a missing reading.

## 0.8.17 (prerelease)

- **Read a clipped Codex question in Needs you.** Choose **Expand question** to request a larger view. Close a history search or return to the choices without sending the draft. Pick an answer in a separate step.
- **Tell wrapped choices apart.** Codex follow-up buttons include the rest of a label when another option follows it. Vapor matches replies even when Codex shortens the title or replaces line breaks with spaces.
- **Spot short choices in replies.** Vapor’s local reader recognizes more brief and multilingual questions. Highlighting a line sends nothing.
- **Choose when a mission works.** [Preview a mission](docs/missions.md#choose-what-wakes-the-mission) with a scheduled worker, a manager that checks for changes, or a GitHub Actions run. Use `--for 5d` to pause and receive a report after five days.
- **Pace background work.** Set a weekly fuel target, an optional upper limit, and how long work can wait. Inspect the forecast and the next check with `vapor mission show ID --json`.
- **Leave recovery with the manager.** The manager sees failed starts, retry times, and earlier answers that apply to the same brief and folder. A repeated worker failure goes to the manager before it reaches you.

## 0.8.16 (prerelease)

- **Follow a request to a reviewed draft, passing checks, or a confirmed merge.** Choose a stopping point with `vapor work start --until`. [Find earlier requests, check the queue, or preview a handoff](docs/work.md#choose-a-stopping-point) from a project folder. A review assignment or transfer to an eligible session queues a notice.
- **Try a check without replacing another result.** Use [`vapor field replay` with `--diagnostic`](docs/field.md#try-a-check-without-replacing-the-result). Field shows how many open requests rely on a decision or require a check. File reservations keep the `work` command and JSON name.
- **Review work from one snapshot.** Home reads open requests, Field decisions, check results, and pull request status together. Finishing a request checks the evidence and commit again.
- **Check a summary forecast against Trail prices.** When a model lacks an exact price, Vapor asks the bundled Trail for a price reference in the same family. The selected model stays the same.

## 0.8.15 (prerelease)

- **Answer a client question in Needs you.** Choose a reply or type one when Vapor can verify the prompt and its controls. Choose Show question to reveal a queued Codex question. When a layout is unfamiliar, Vapor can show the original wording without sending keys.
- **Spot possible questions in a reply.** Vapor highlights lines on this machine without a download. The optional Muse Glimmer reader uses a local model that is already running. Neither reader sends an answer.

## 0.8.14

- **Keep a review through a handoff.** [Track a request](docs/work.md) with `vapor work` in a session or a mission. A review applies to one commit. A transfer preserves the next step, required checks, and any action whose outcome needs confirmation.

- **Check Node tests by their source names.** Field matches hashes and backslashes in test names against the Node TAP report. [Review and replay affected checks](docs/field.md#add-a-check-to-another-project) to refresh their pins.
- **See when a monitor key refers to different work.** `vapor monitor add` reports the requested and active targets and leaves the active monitor in place. Timers count time spent waiting for earlier polls when checking their deadline.
- **List models with price references.** The bundled Trail 0.6.19 supplies model names for forecast advice. Quota windows can include worker calls attributed through a parent. Forecasts require direct billing evidence.

## 0.8.13 (prerelease)

- **Watch a schedule or GitHub Actions run across harness switches.** Run `vapor monitor add --every 10m --max-checks 24 --until 12h --label "Beta review" "Check build status."` or `vapor monitor add --github-run <url> "Proceed after the build."` inside a session. `vapord` stores the monitor, wakes the same session after login switches, cross-client harness switches, wrapper upgrades, or daemon restarts, and stops when you run `vapor monitor done <id>`.

## 0.8.12 (prerelease)

- **Check a fix against the case that failed.** Run `vapor field checks` in a project with a catalog. Inspect the example, its control, and the command. Replay the named cases and use `--review` to compare revisions before writing a pull request.
- **Require tests before a mission finishes.** Use `--require-checks` with [mission create or edit](docs/missions.md#require-a-passing-test-before-a-mission-finishes). Only a pass reported from a terminal outside a session on the current clean revision counts. An interrupted replay or a replacement decision calls for a new run.
- **Keep `--version` read-only.** `vapor --version` prints the version without creating telemetry or state files in `HOME`.

## 0.8.10 (prerelease)

- **Pass a decision to another session.** Use `vapor field ask "When should uploads retry?"` to find related decisions across worktrees. Check the writer and source. Use `vapor field find --file src/upload.rs` to see reservations, notes, and chapters. [Try the handoff](docs/field.md).

## 0.8.9 (prerelease)

- **Reply from the session list.** Click a session or press Enter to read the latest response, review earlier turns, and type or dictate a reply. Press Ctrl+R to open the session in Rex.
- **Reply from your iPhone.** Pair your phone in Vapor for Mac settings. In Nearby sessions on iPhone, open a session, review a draft, and send it to the Mac on the same network.

## 0.8.7

- **Review mission edits in Needs you.** A session outside a mission can propose changes to its title, brief, schedule, or worker count. Check the changed lines and choose Allow once or Reject. An approval covers that edit alone.
- **Return to a waiting question in Rex.** On macOS, Vapor can bring its open screen forward after six seconds without input in the session that asked. It highlights the request without choosing an answer. Turn this off with `vapor settings focus-needs off`.

## 0.8.5

25 December 2026. Vapor 0.8.5 replaces 0.7.85 as the latest stable release.

- **OpenCode curated models, OpenRouter search, and Zero Data Retention.** Replaces the initial three OpenRouter choices with 10 curated models across daily drivers and frontier options, updating the prompt's Kimi choice to Kimi K3 and adding GLM 5.4. Zero Data Retention is on by default for OpenRouter (`--no-zdr` allows other hosts). Filter OpenRouter models with `vapor opencode models [query]` or **Search OpenRouter** in the prompt's OpenCode row.
- **OpenCode auto mode and stream recovery.** Runs curated OpenRouter models with automatic tool approval by default, requires manual review for non-curated OpenRouter models unless `--auto` is passed, and recovers interrupted OpenRouter streams.
- **Start missions from a session.** Local Vapor sessions outside a mission can run `vapor mission create` directly. Vapor auto-approves folder trust for mission worktrees and backfills the mission repository folder for linked-worktree workers on reopen and update handovers.
- **Rex Remote Control guidance.** Keeps Rex Remote Control setup guidance visible on repeated opens.

## 0.8.4 (prerelease)

24 December 2026. Vapor 0.7.85 stays the latest release.

- OpenRouter can send the charge in a separate message after the answer ends. Vapor accepts that receipt for OpenCode sessions and optional paid summaries. A missing receipt leaves the charge pending.
- If a sandbox blocks a side chat reply before it leaves your session, Vapor says the reply was not sent and tells you when you can retry. If the service times out, it may have queued the reply.

## 0.8.3 (prerelease)

24 December 2026. Vapor 0.7.85 stays the latest release. A copy that follows the stable channel moves to 0.8.3 only when you ask for this version. After the update, an open screen and most resting sessions of 0.8.0, 0.8.1, and 0.8.2 change to it by themselves. One where Claude Code suggests your next message can stay in its version.

### New

- **Keep a work login separate.** Open it under Usage and choose **Keep separate…**. It has its own instructions and tools, and no session moves there or away. The other logins of a client share those of its first one.
- **An equal model first.** At a limit, an equal model in another client comes before a weaker one in the session's own. A weaker one runs only if no login of that client offers the session's model.
- **The free reset first.** Vapor claims a Claude Code login's free reset before the session moves, as it did for Codex. With no room on any login of a client, it claims another one's.
- **Waiting.** A waiting session names the login that is back first and the time. It stays on its own if that has room again within ten minutes.
- **Long requests.** Vapor shows all of a request that is longer than its pane, and can answer it. A long edit waits for you unless a fixed rule allows it.
- **Requests in Antigravity.** With **Approve routine permissions** on, Vapor answers those that it can judge.
- **Added folders.** A folder from `/add-dir` or `--add-dir` goes along to the next login or client.
- **Signs in the list.** A waiting session shows `!` for a permission, `?` for a question, and `◇` for a sign-in.

### Fixed since 0.8.2

- A session could move by itself to a login billed per token before your others were full. None goes there while you have another one. To start one there, choose **New session** on its page under Usage.
- Vapor took the message that Claude Code suggests for a draft, so messages and updates waited.
- A Claude Code session stayed on a login whose plan had ended or, in Rex, whose sign-in had. It moves on.
- `/resume` onto a conversation that had once stopped at a limit made a Claude Code session leave its login.
- A conversation from Claude Code's own list ran without `max` and Ultra.
- Claude Code could start in fast mode, which costs credits, if somebody had used `/fast` on that login.
- If a project imports files from elsewhere, its session moved to no other Claude login. Vapor repeats your answer.
- In Codex and Antigravity, a request with an emoji or Chinese characters waited for you.
- While you spoke an answer, clicks on the last row's keys didn't count.
- News about a pull request reached a worker whose mission was paused or at its limit.
- A mission with a limit stood still without a word when Vapor couldn't count what it used. **Needs you** asks after about two minutes.
- The forecast made a client that takes over others' work last too long.
- After `vapor update --rollback`, an open screen closed. It goes on in the older release.
- A session could leave its login right after Vapor had claimed that login's free reset. It stays.
- After a move, Claude Code waited with background agents that the old login's limit had stopped. It hears that it can go on with them, and Codex and Antigravity hear where to find what is left.
- If Vapor's service answers nobody for a minute, it starts again.

## 0.8.2 (prerelease)

23 December 2026. Vapor 0.7.85 stays the latest release. A copy that follows the stable channel moves to 0.8.2 only when you ask for this version. After the update, the open screen and the sessions of 0.8.0 and 0.8.1 change to it by themselves.

### Fixed since 0.8.1

- After a passing error of the provider, such as an overloaded service, a session in Claude Code 2.1.357 stood still until you typed. The client shows new words in its empty editor then, and Vapor took them for a draft. The session tries again by itself.
- For the same reason, a session whose sign-in had ended stayed on that login and didn't say why. It moves to another login, or tells you what it needs. A session whose request was too large stayed on “working” in the list. It counts as finished.
- “Use them”, in the question about a login's own instructions or settings, gave that login the `settings.json` of your first one. If that file keeps conversations for a shorter time, Claude Code deleted the login's older ones at its next start. A login that keeps them longer keeps its own `settings.json`, with the hooks that this file names. If you chose “Use them” in 0.8.0 or 0.8.1, such a login gets its file back before its next session starts.
- A session that waits for its next try forgot it when Vapor's service restarted in between. It goes on once the service is back.
- If you spoke an answer, chose another one, and pressed Enter while your last words still came in, Vapor sent the words. It sends the answer that is highlighted.
- If you spoke in the prompt and pressed Enter in the list of files, commands, or folders before your last words had come, the prompt started. Enter takes what is highlighted.
- A question about a folder, or about the copy of a conversation, waited for you when Vapor's service was away at that moment, or the session went on in a new conversation. Vapor answers it once the service is back.
- A reply that you send from Vapor's screen could be refused, or wait in the session's editor, because the client drew something in the moment of the key. Vapor types it again.
- In Claude Code's classic renderer, a session with a stashed draft could move to another login and leave the draft behind. It stays with its draft.
- `vapor sessions resume` with an earlier ID could open the older conversation, if the provider's refusal had come late into it. It opens the copy in which the work went on.
- In a narrow pane, a session at its limit couldn't go on in Codex if the path of its folder took several rows. It goes on there.

## 0.8.1 (prerelease)

23 December 2026. Vapor 0.7.85 stays the latest release. A copy that follows the stable channel moves to 0.8.1 only when you ask for this version. After the update, the open screen and the sessions of 0.8.0 change to it by themselves.

### What is new

- **Speak a prompt or an answer.** Press F2 on Vapor's screen. Space pauses, Esc takes back what you said, and Enter sends it after your last word. A program on your Mac [turns the sound into words](docs/voice.md). You need macOS 26 or later.
- **See what each session does.** Rows for Codex and Antigravity say what they run, as those for Claude Code do, and count what goes on in the background. The preview shows a session's chapters and its last steps.
- **See every key.** Press `?`.
- **Limit a mission.** `vapor mission edit "Docs" --limit 500` sets the most fuel that a mission may use in seven days. At the limit, Vapor starts no more work and asks you once.
- **Keep a Codex conversation at a limit.** A Codex session opens the same conversation on its next Codex login, as a Claude Code session does. Both stay in the folder or worktree where they work.
- **Keep your choice everywhere.** A session keeps the model, effort, and permission mode that you chose, on every login, in every client, and when it opens again. Opus at max with Ultra goes on in Codex as Astra with Ultra, and comes back as it was. In plan mode and in a read-only sandbox, each question waits for you.
- **See what stands in for your default.** When your default model has no room, a new session starts with an equal one that has room. The prompt says which and why before you press Enter.
- **Follow a conversation that moved.** `vapor sessions resume` leads from an earlier ID to the place where the conversation went on. If the agent went on in more than one copy, it lists them.

### What works differently

- A full five-hour limit alone never uses up a free reset. Vapor claims one when a full week stops work, or when the offer is about to expire.
- In a new conversation after a limit, the client goes on with the work that was cut off. After a finished answer or an open question, it recaps instead. If Vapor couldn't read the old conversation, **Needs you** says so.
- Claude Code can go on with paid credits once a login is full. Vapor stops that turn while no tool runs, and the session moves or waits. After that, only a message that you send yourself uses credits, or a turn for which you chose them in Claude Code's menu.
- When no login of its client has room, a session goes on in Codex before Antigravity, and never with a smaller model. Sessions that reach a limit together go to different logins.
- A mission uses a login that is billed per token only if none of your other logins could run it. Its worker moves to another client only if the mission allows the model that it would use there.
- Vapor answers Codex's folder question on Linux, too. For a repository around the session's folder, or for another folder to which the session moves, it answers only if one of your logins trusts it already. If one of your Codex logins has the folder as `untrusted`, the question waits for you on every Codex login.

### Fixed

- Vapor's service could stop answering for good while it answered a client's question about a folder. It doesn't any more.
- When Claude Code reports a dialog, a limit, or the end of its turn and Vapor sees nothing of it, Vapor has it draw its screen again.
- A session could stand at its limit beside a login with room, because Claude Code drew a line in the moment of the switch, or because one start failed. Vapor tries again, and the pane names the login. If that login doesn't trust a folder from `--add-dir`, the session moves without the folder, and the pane says so.
- A menu in Claude Code, or words that Vapor had typed for a session, could wait until you came, because the client passed over Vapor's Enter. Vapor presses it again. If its words still stand there after a minute, **Needs you** says so.
- A long message that moved with its session could wait in the editor, because the client shows only “[Pasted text #1]” or “[Pasted Content 1500 chars]” in its place. Vapor recognizes its own text there and sends it.
- In Claude Code's classic renderer, a session at its limit could go on in a new conversation, although the next login could have opened its own. It keeps its conversation.
- `vapor claude --resume` and `--continue` could open a conversation that a running session had open, and both wrote into it. They name that session instead.
- A Codex conversation that the next login can't read goes on in a new one. A long turn could make a session open another conversation at a switch, and doesn't any more.
- When a pane got wider, the highlight of a long request could move from “Show all” to “Allow once”. It stays on the same answer.
- When the disk was full, Vapor deleted the last record that brings a session back after Rex ends. It keeps that record and writes a new one as soon as it can.
- A reopened Antigravity session runs its own model again, and not the one that you chose last in another session.
- A session could get a message twice: after a switch if the message had waited in Claude Code, and after an update if Vapor's service had restarted in between.
- A script that waits in `vapor ask` gets its answer also after its terminal has closed or Vapor's service has restarted.
- The forecast counted two entries of one account as two logins, so “Depleted” came too early. It left out the work that an empty client sends to the next one, so a client could seem to last longer than all logins together.
- A mission's fuel counts every call that an answer of Claude Code took, and says “at least” for fast mode.

## 0.8.0 (prerelease)

23 December 2026. Vapor 0.7.85 stays the latest release. A copy that follows the stable channel moves to 0.8.0 only when you ask for this version.

Vapor is now one screen in [Rex](https://www.superlogical.com/rex). Start coding agents there, answer them, find them again, and see when your usage runs out.

### What you can do

- **Start sessions from one prompt.** Type what you want and press Enter. The session runs in the background in its own Rex tab. Tab opens the list of models, Shift+Tab raises the effort, and Up brings back earlier prompts. Vapor no longer picks a model from the words you type.
- **Answer every session in one place.** Permission requests and questions wait under **Needs you**. Vapor checks that the pane still shows the same request before it sends your answer.
- **Keep going at a usage limit.** Vapor can claim a free reset or move the session to another login in the same pane. When no login has room, the session waits and goes on after the reset.
- **Find a session again.** Ctrl+F searches titles and chapter summaries, including those of closed sessions. Enter reopens a closed session with its conversation. `vapor claude --continue` opens the last conversation in a folder, whichever login has it.
- **Hand longer work to a mission.** Its manager starts sessions, checks their work, and tries another way when one fails.
- **See how long your usage lasts.** One line says when you run out, or how much of the week expires unused.
- **Decide what Vapor does by itself.** The first start lists model quality, claims, approvals, retries, switches, and summaries. Change them later with `vapor settings`.

`vapor claude`, `vapor codex`, and `vapor agy` run in the Rex pane where you type them. From another terminal, they open a tab in Rex. Add `--here` to stay in that terminal.

### What is gone

- Forum, Field, Files, Links, notes, plugins, triggers, workflows, backups, and mission fuel budgets have left Vapor, with their commands. So have Cloud Relay, sync between machines, and the search in old prompts and pictures.
- Agents give their results in the last message, because the `report` command is gone. `vapor ask` puts a decision to you.
- The Mac app lists sessions and logins from 0.8.0, but most of its buttons fail. The iPhone app needs Cloud Relay. Keep 0.7.85 if you depend on either.
- `vapor land` watches pull requests on GitHub and GitHub Enterprise only.
- Voice input isn't part of this prerelease.

### In scripts

- Use `vapor ask --no-wait` where you had `--forum`, and `vapor mission archive` where you had `end`.
- Start OpenCode with `--model <id>` or `--local`. The `--auto` and `--choice` flags are gone.
- `vapor --help` lists what remains. An old command says what to use instead, or that it left.
- With `--help`, a command prints help and does nothing else. A word that it doesn't know is an error.

### Keys in your shell

Your login pays for a Claude Code session that Vapor starts, even if your shell has `ANTHROPIC_API_KEY` set. The commands that the agent runs get the key, but hooks and MCP servers don't get it from your shell. If `CLAUDE_CODE_OAUTH_TOKEN` is your only sign-in, run `vapor harness login claude` once. If you set `ANTHROPIC_BASE_URL` to another service or use a cloud provider, nothing changes.

### Fixed

- In Rex, Claude Code moves rows on its screen instead of drawing them again. Vapor 0.7 lost track of them and could miss questions, permission requests, and usage limits. Vapor follows them now.
- In Claude Code's classic renderer, the title of a session stands under every dialog, and Vapor 0.7 didn't read past it. Vapor reads those dialogs now.
- When a session changed its login, Vapor 0.7 could end Claude Code so quickly that it took this for a crash and changed to its classic renderer. Vapor gives it time to end now, and the next client draws like the last one.

### Go back

`vapor update --rollback` returns to the release you had, and `vapor daemon restart --force` starts the service with it. Sessions keep running, and 0.7.85 reads its data as before. Missions that 0.8.0 took over are paused there.
