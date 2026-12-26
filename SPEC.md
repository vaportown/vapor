# What Vapor does

Vapor is one screen in [Rex](https://www.superlogical.com/rex), the terminal, and a desktop window on macOS and Linux. On a Mac, the menu bar and the full window share one running screen. You start coding agents from it, answer them, find them again, and see how much usage you have left.

Each sentence below has a name. A test that proves one names it in a comment, such as `// [queue.answer-once]`, or starts its own name with it, such as `queue_answer_once_after_a_lost_reply`. `python3 scripts/spec.py` lists the sentences without a test. A change that makes a sentence false changes the sentence too.

A **client** is the program that runs an agent: Claude Code, Codex, Antigravity, or OpenCode. A **login** is one AI subscription set up on this machine. OpenCode uses none, so Vapor never moves its sessions or answers their permission requests. A **judge** is a model, on another of your logins if one is ready, that says whether one request is safe. A **mission** is work that continues until you stop it. Its **manager** is a small program that wakes a model when something needs judgment. A **handoff** is a file that tells a new conversation what the old one did.

## The screen

- From top to bottom, the screen shows the prompt, what needs you, sessions, missions, and usage. Each has a heading and, from 24 rows on, rows of its own. An empty list takes no space. From 27 through 50 columns with at least 12 rows, tap Sessions, Missions, or Usage at the bottom to give one list the space below the prompt. A count leads to requests that are out of view. `[screen.rows]`
- The footer above the tabs, or the last row in a wider pane, spells out what the highlighted row shortens, such as a model's release or a login's name, and says what Enter does there. `[screen.foot]`
- Where the sessions have room to spare, their last row counts those closed in the last seven days and leads to them. It goes away when the count reaches zero. `[screen.way-back]`
- Letters and pasted text go to the text cursor, which starts in the prompt. On a row or in an empty prompt, `?` shows the keys. There, Ctrl+B previews an issue offline. Esc goes back, and Enter opens the draft on GitHub. On a row, `/` searches the sessions. A letter or digit that acts becomes text when you type on within 600 ms. `[screen.letters]`
- A click or a tap can do everything that a key can do on a row. It counts for the row that stood there when you made it, wherever that row is by then, and does nothing if the row is gone. Pointing at a row only shades it and changes the preview. `[screen.tap]`
- A row that is new or has moved ignores Enter and taps for 400 ms. In a layout preview, only the review controls take input. Applying a choice preserves the draft, answers, and row actions. `[screen.guard]`
- The prompt, the choice above it, and the answers fit at 40, 60, and 80 columns. From 92 columns on, a preview stands beside them, and from 219 on, the sessions stand beside that, in as many columns as fit. Ctrl+O compares the current and proposed session rows at this width, including which model names a PR count or number would hide. `[screen.widths]`
- An unchanged screen writes nothing but the moving signs of what works, and Vapor reads what a session does only while its row is in view. At the 95th percentile, CI allows 20 ms for the first frame and 8 ms for a key press. `[screen.fast]`
- When the local service switches to another installed build, the open screen reloads in the same pane, even if the version number matches. Every restart restores the unsent prompt and the choice. `[screen.restart]`
- Only you can act through this screen. Vapor refuses an agent that tries to answer a request, change a setting, or open a session in Rex. An agent can compare layouts on sample sessions and read the saved choice. You apply a choice from the screen. `[screen.person-only]`

## What Vapor does by itself

- Unless you turn them off, Vapor claims free usage resets, approves routine permissions, continues incomplete turns, switches logins at usage limits, and summarizes sessions. An update keeps what you turned off. `[settings.on]`
- Under the prompt, the first run shows one step at a time, such as getting Rex or adding a login. Then a list shows Model quality and these five choices once. Enter keeps them, and Vapor writes no summary before that. `[settings.first-run]`
- Vapor saves a change on the screen or with `vapor settings` and applies it at once, including in open sessions. With “Continue incomplete turns” off, Vapor types nothing on its own to continue a session you started. `[settings.now]`

## Prompt

- Enter uses the client, model, effort, and login shown above the prompt and the folder shown below it. Vapor never chooses a model from the words in the prompt. Running `vapor` in a project sets the folder only for an empty prompt. `[prompt.choice]`
- One Enter starts one session in the background, even if the reply is lost. The next prompt keeps the folder and restores the default model and effort, and Up on an empty prompt brings earlier ones back. `[prompt.start]`
- Tab opens a list of every client, model, and effort level, with what the login for each client has left. Search OpenRouter opens a separate search field. Choosing a result returns to the unsent prompt with that model selected. Ultra is a switch of its own that goes with xhigh and max. Enter on a model that is used up starts nothing and says when it returns. `[prompt.models]`
- A known name after `@` selects a client, model, effort, or folder, and a file stays in the prompt as its path. With `@mission`, your text becomes the brief of a new mission. A command after `/` at the start does what its key does. Any other word is sent as you typed it. `[prompt.names]`
- On a Mac with macOS 26 or later, F2 writes what you say into the prompt or into an answer. A recognizer on the Mac does the work, and Vapor neither stores nor sends the sound. Enter starts nothing from words that the recognizer never confirmed, and the microphone closes when you leave the pane. `[prompt.voice]`
- A model's name means its newest release. Vapor tries logins with that release and the chosen effort first, and tells you if it starts with an older release or lower effort. `[prompt.newest]`
- Until you save a default, a new session runs the strongest model of your first client. That is Opus on Claude Code, else Astra on Codex, else Neon on Antigravity. Model quality starts at Best, which means the highest effort, and Balanced means medium. Ultra stays off, and Fable comes last, until you choose them. When the default has no room, the prompt shows an equal model that has some and says why, unless you turned off switching logins. Enter starts that one. `[prompt.default]`

## Needs you

- The highlighted item shows who asks, the request, and its answers. The others have a row each where there is room, and the heading counts them all. On macOS, after six seconds without input in the foreground Rex session that asked, Vapor can return to its open screen and highlight the request without choosing an answer. Turn this off with `vapor settings focus-needs off`. `[queue.first]`
- After an answer, the next item opens, but a sign-in or a step in the browser stays an item until it is done. After the last one, the heading says “All clear” for a moment. `L` puts an item behind the others, and a tap on the heading shows the whole list. `[queue.next]`
- Only Enter or a tap sends an answer, and a new item never takes the text cursor. A request for permission has no answer chosen beforehand when it is about money, secrets, or a large deletion, or when an agent wrote it itself. `[queue.person-answers]`
- An answer reaches the prompt it was given for, and reaches it once. A spoken one waits for its last words first. `[queue.answer-once]`
- When the prompt has changed or someone answered first, Vapor sends nothing and says why. `[queue.changed]`
- An answer to a long command or a change to files counts only after all of it was on screen. `[queue.show-all]`
- Every prompt that waits for you is an item. One that Vapor can't read in full and with certainty offers no answers and opens in its pane. `[queue.unsure]`
- With “Approve routine permissions” on, the client's own review, a fixed rule, or a judge can allow a permission request once, without you. Vapor also answers the trust question for the launch folder. If a mission starts at the root of the main or a linked Git worktree, Vapor can trust that repository for a worker in another worktree. A wider folder or a folder the session moved to otherwise needs prior trust on a login of the same client. When the session moves to another login, your yes to either Claude Code or Codex counts. If one of your Codex logins has a folder as untrusted, the question waits for you on all of them. `[approvals.judge]`
- Vapor never denies a permission request, and fixed rules leave money, secrets, and large deletions to you without asking the judge. What Claude Code asks in plan mode or auto mode waits for you, too. `[approvals.person]`
- With “Approve routine permissions” off, `--approvals off`, or `{"mode":"off"}` in `~/.config/vapor/approvals.json`, permission requests wait for you. `[approvals.off]`

## Sessions

- The heading counts the agent sessions in open Rex panes as working or done, and leaves out those of a mission. `[sessions.count]`
- Where the list has room, a second row says what each session does: its steps, its pull request, or the file it edits. At rest, that row says what the session did last. `[sessions.live]`
- The list shows Rex's groups, tabs, and panes in Rex's order, and follows when they move. `[sessions.rex-order]`
- `vapor claude`, `vapor codex`, and `vapor agy` run in the Rex pane where you type them. In another terminal, they open a tab in Rex unless you add `--here`, which they need over SSH. What a script or an agent starts runs in place, and so does a command without a screen, such as `vapor claude -p`. `[sessions.by-hand]`
- Vapor creates up to three groups as needed and keeps them first in Rex, in the order `♨︎ Vapor`, `◎ Sessions`, and `❖ Missions`. Groups you create or rename keep their names and relative order. Vapor never rearranges tabs or panes. `[sessions.rex-untouched]`
- A session’s title can start with `[project]` to set the badge. Otherwise the badge uses a single project named in the title from recent folders or `~/src`, falling back to the launch folder. Unless you turn off “Summarize sessions”, Vapor groups turns into chapters and summarizes each chapter. `[sessions.chapters]`
- In the list, Tab shows all, working, done, or closed sessions, and Shift+Tab sorts them by last update or in Rex's order. Search covers titles and every chapter, puts the best match first, and answers a letter within 8 ms over 1,500 chapters. `[sessions.search]`
- In `vapor field` and the standalone `vapor-field`, worktrees share notes and one current decision per topic on this computer. A standalone name grants no session authority. You can see who wrote each record, what it replaced, and the chapter it cites while the summary is available and unchanged. Only you can replace your decision. Only one writer can reserve a path at a time. The reservation ends after an hour or when marked done, and it never locks the file. `[field.project]`
- Opening a session brings its pane forward, with a median response time under 20 ms within a Rex group. `[sessions.open]`
- Reopening a closed session resumes its saved conversation. If it has none, its request and choice go back to the prompt, and Enter starts it again. After Rex restarts, one item offers to reopen the sessions that ended with it and counts those cut off during work or a request. The list marks each with ↺ until you open it or it works again. `[sessions.reopen]`
- Reopening a session keeps its model, effort, and limits on automatic help even with Rex recovery off, and the preview shows the model and effort that run. An Antigravity session keeps its own model, although `/model` there sets one for all. `[sessions.options]`

## Missions

- The heading counts active and paused missions and leads to the archived ones. The list shows what needs you first, then what works, the soonest next check, and what is paused. Enter opens a mission's chat. Press → or tap More in a narrow pane to read its brief, sessions, and log in place. `vapor mission show ID --follow` prints new log entries. `[missions.list]`
- A bar compares what the active missions used in the last seven days. Vapor counts each answer of a mission's chat, its manager, and its workers once, including the agents that they start, on every login and client. The details say “at least” where Vapor can't read or price a part of it. A mission without any counted use has neither a bar nor a number. `[missions.fuel]`
- A mission has no limit until you set one, such as 500 fuel in seven days, in its chat or with `vapor mission edit "Docs" --limit 500`. One fuel is one US cent at the API's price. At the limit, workers finish their turn, and none starts or gets more work until you raise it or enough of the seven days is over. Only you can raise it. `[missions.limit]`
- You can pause, resume, check, archive, or reopen a mission from the list, and edit its brief in the chat or with `vapor mission edit`. A local session outside a mission can propose a title, brief, schedule, or worker count in Needs you. Only your approval applies that edit, once, while the settings match. The log names the session. `[missions.chat]`
- When a session of a mission fails or goes silent, the manager tries again or tries another way without you. `[missions.recover]`
- A manager's turn takes effect whole or not at all, and never when you changed the brief, answered, or decided something meanwhile. `[missions.turn]`
- A manager's turn has no way to run a command, change a file, or open a web page, whatever the files it reads ask for. It reads nothing outside the mission's folders. `[missions.reads-only]`
- One start opens one pane, even after a crash. You or an agent in a running local session outside a mission can use `vapor mission create`. The log names the source. A retry with the same brief, folder, and key in that session returns the same mission. Starting it gives the agent no right to edit it. `vapor shepherd mission` previews one local health check every two hours with Sol at low effort. Add `--enable` to start the first run. Each folder gets one mission. Repeating the command keeps its settings and any pause. `[missions.start-once]`
- A mission's workers can run on any client with a model that you allow, at the mission's effort or a higher one. If no login has room at that strength, a new worker waits. It gets a weaker model only if you allowed that model for the mission, and a lower effort only if no login with room offers yours. The mission's row then says why, and the chat gets one message. Only you can turn on Ultra for a mission. Its manager uses Opus on Claude Code or Astra on Codex at the chosen effort. After two unsuccessful repairs, the next repair uses max on the same model. `[missions.any-client]`
- While a mission is active, the last login with room keeps 10% for managers until an hour before its reset. A session uses that only after you press Enter in it. `[missions.reserve]`
- An active mission always has a time for its next check. When every login is empty, missions wait and go on at the first reset, and one item in the queue says so when that takes hours. A worker uses a login billed per token only when no other login could run its mission. `[missions.wait]`
- A paused or archived mission starts nothing. `[missions.stop]`

## Usage

- The heading says for each client when its logins will be empty, when one is back, or how much is left. Where the pane has room, words beside the curve of all logins say when every login will be empty and what resets next. If the logins last, they say what percentage of the full weekly allowance will expire unused. `[usage.line]`
- The forecast counts only resets that are scheduled or that Vapor claims by itself, and only logins that work can reach without you, each of them once. For each client it also counts the work that moves there once another one is empty. `[usage.forecast]`
- Logins are grouped by client with the soonest reset first, and one with at most a tenth of its five-hour limit left comes last. Vapor uses them in that order, but a login that can't carry another session for long gets one only after the others of its client. A desktop app can check a login and send one text request over private pipes. Vapor uses an available local login for that client and releases it on completion or disconnect. `[usage.order]`
- Each login shows what is left, how long that lasts, when it resets, and its speed over three hours, or why it can't be used. Empty logins of a client that stand next to each other share a row until you open it. A pane without room for every login shows the most important ones, one for each client first, and a row that opens the rest. `[usage.login]`
- Opening a login shows the actions available for it, such as signing in, setting or lifting a hold, claiming a reset, switching logins, or removing it. One that was full when it was put on hold asks to come off hold once it has room. An open login also shows how many usage limits your sessions reached in the last 30 days, and after how many they went on without you. It lists the others. `[usage.actions]`
- A login that you add in Vapor uses the instructions, permission rules, skills, and MCP servers of the first login of its client. With “Approve routine permissions” on, Vapor also brings an undecided login that has its own into line and puts its old files aside in before-sharing. With it off, one item asks first. Vapor deletes nothing, waits until no session runs there, and moves no session to or from a login that you keep separate. `[usage.same-files]`

## Behind the screen

- When a login's week runs out, Vapor claims its free reset before the session moves, unless the week soon resets by itself. When no login of the client has room, it claims the reset of another one, too. It also claims one before the offer ends, if at least a third of the week comes back, and in the last hour whatever comes back. A full five-hour limit alone uses none, and Vapor never buys one. When it can't or may not claim one, an item in the queue says so. `[limit.claim]`
- At a usage limit, a session goes on in the same pane with another login of its client that has room, at the same model and effort, unless you turned off switching logins. Claude Code and Codex open the same conversation there, and a message that waited in the old client isn't lost. In Antigravity, or if that conversation doesn't open, the work goes on in a new one with a handoff. A login that doesn't offer that model takes the session only if no login of the client does, and the pane says so. No session starts on or moves to a login that shows no limits by itself, because that one can be billed per token, unless you have no other. `[limit.switch]`
- When no login of its client has room, the session goes on in another client, unless you turned off switching logins or clients. A new conversation starts there with a handoff. It runs that client's strongest model at the same effort. A login that offers less never takes the session, and Antigravity comes last. `[limit.other-client]`
- When no eligible login has room, the session waits until one does, and names the login that is back first and the time. It also waits if its own login has room again within ten minutes. With switching off, it waits for its own login. Claude Code can go on with paid credits at a full login. Vapor stops that turn once no tool runs, and after that, only what you send or choose yourself uses credits. `[limit.wait]`
- Vapor stops the old client only after the new one is ready and the limit is confirmed again. If you type a draft in the meantime, Vapor cancels the switch and keeps the draft in the original session. `[limit.safe]`
- Output from an agent can't crash the terminal reader or make it read outside its memory. `[terminal.safe]`
- `vapor land` merges a pull request only at the commit whose checks passed. `[land.commit]`
- The installer checks the release checksum over HTTPS, `vapor update` verifies the signed manifest, and both refuse known withdrawals. `[update.signed]`

## Before a job

- `vapor shepherd check` tells you whether a job's scratch space and pending writes leave the reserve you chose on the output volume. It reports unknown if the estimate or reading is missing. It starts no job, creates no folder, and reserves no space. You can turn on a local disk watch. A drop below your reserve opens one item in Needs you until you dismiss it, pause the watch, or the disk reaches your recovery threshold twice in a row. `[shepherd.disk]`

## On another machine

Run Rex, Vapor, and your clients together on each machine. Each machine keeps its own sessions and logins.
