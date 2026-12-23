# What Vapor does

Vapor is one terminal screen that runs in [Rex](https://www.superlogical.com/rex). You start coding agents from it, answer them, find them again, and see how much usage you have left.

Each sentence below has a name. A test that proves one names it in a comment, such as `// [queue.answer-once]`, or starts its own name with it, such as `queue_answer_once_after_a_lost_reply`. `python3 scripts/spec.py` lists the sentences without a test. A change that makes a sentence false changes the sentence too.

A **client** is the program that runs an agent: Claude Code, Codex, Antigravity, or OpenCode. A **login** is one AI subscription set up on this machine. OpenCode uses none, so Vapor never moves its sessions or answers their permission requests. A **judge** is a model, on another of your logins if one is ready, that says whether one request is safe. A **mission** is work that continues until you stop it. Its **manager** is a small program that wakes a model when something needs judgment.

## The screen

- The screen shows the prompt, what needs you, sessions, missions, and usage in order, skips empty rows, and adds a preview and sessions on the right when space allows. `[screen.rows]`
- When no sessions are open, a dim count of sessions closed in the last seven days opens the Closed list and disappears when the count reaches zero. `[screen.way-back]`
- Letters and pasted text go to the text cursor, which starts in the prompt. `[screen.letters]`
- A click or a tap can do everything that a key can do on a row, and pointing at a row changes only the preview. `[screen.tap]`
- A row that is new or has moved ignores Enter and taps for 400 ms. `[screen.guard]`
- The prompt, the choice under it, and the answers fit at 40, 60, and 80 columns. `[screen.widths]`
- At 219 columns or more, sessions appear side by side, and Vapor reads recent activity only for visible sessions and shows it when space allows. `[screen.wide]`
- An unchanged screen writes nothing, and the 95th percentile stays within 50 ms for the first frame and 8 ms per key press. `[screen.fast]`
- After a restart, the unsent prompt and the choice are back. `[screen.restart]`
- A session that asks for something only a person may do is refused. `[screen.person-only]`

## What Vapor does by itself

- Unless you turn them off, Vapor claims free usage resets, approves routine permissions, continues incomplete turns, switches logins at usage limits, and summarizes sessions. `[settings.on]`
- The first run lists these five choices once. Enter keeps them. Vapor waits for your choice before writing summaries. `[settings.first-run]`
- Vapor saves a change on the screen or with `vapor settings` and applies it at once, including in open sessions. `[settings.now]`
- Only you can change a setting. Vapor refuses an agent that tries. `[settings.person]`
- With “Continue incomplete turns” off, Vapor types nothing on its own to continue a session you started. `[settings.quiet]`
- An update keeps what you had turned off. `[settings.kept]`

## Prompt

- Enter uses the client, model, effort, and login shown above the prompt and the folder shown below it. Vapor never chooses a model from the words in the prompt. Running `vapor` in a project sets the folder only for an empty prompt. `[prompt.choice]`
- One Enter starts one session in the background, even if the reply is lost. The next prompt keeps the folder and restores the default model and effort, and Up on an empty prompt brings earlier ones back. `[prompt.start]`
- Tab opens a list of every client, model, and effort level that shows what the login for each client has left, and Ultra is a switch that goes with xhigh and max. `[prompt.models]`
- A known name after `@` selects a client, model, effort, folder, or mission, and a file stays in the prompt as its path. A command after `/` at the start does what its key does. Any other word is sent as you typed it. `[prompt.names]`
- A model's name means its newest release. Vapor tries logins with that release and the chosen effort first, and tells you if it starts with an older release or lower effort. `[prompt.newest]`
- Until you save a default, Vapor prefers Claude's Opus or the preferred model of your first available client. If the preferred model is missing, Vapor selects the first model on that row. `[prompt.default]`
- Enter on a model that is used up says when it returns and starts nothing. `[prompt.used-up]`
- A prompt can start a mission, and its text becomes the brief. `[prompt.mission]`

## Needs you

- An item shows who asks, the request, and its answers: the first one on a small screen, and as many as fit on a large one. `[queue.first]`
- After an answer, the next item takes its place, and the count under it opens the list of them all. `[queue.next]`
- Only Enter or a tap sends an answer, and a new item never takes the text cursor. `[queue.person-answers]`
- An answer reaches the prompt it was given for, and reaches it once. `[queue.answer-once]`
- When the prompt has changed or someone answered first, Vapor sends nothing and says why. `[queue.changed]`
- An answer to a long command or a change to files counts only after all of it was on screen. `[queue.show-all]`
- Every prompt that waits for you is an item, and one that Vapor can't read in full and with certainty offers no answers and opens in its pane. `[queue.unsure]`
- With “Approve routine permissions” on, the client's own review, a fixed rule, or a judge can allow a permission request once, without you. `[approvals.judge]`
- Vapor never denies a permission request, and fixed rules leave money, secrets, and large deletions to you without asking the judge. `[approvals.person]`
- With “Approve routine permissions” off, `--approvals off`, or `{"mode":"off"}` in `~/.config/vapor/approvals.json`, permission requests wait for you. `[approvals.off]`

## Sessions

- The row counts the agent sessions in open Rex panes as working or done, and leaves out those of a mission. `[sessions.count]`
- The list shows Rex's groups, tabs, and panes in Rex's order, and follows when they move. `[sessions.rex-order]`
- Vapor moves nothing in Rex. It makes at most three groups, one for its own screen, one for sessions, and one for missions, and renames only those. `[sessions.rex-untouched]`
- Each session has a title. Unless you turn off “Summarize sessions”, Vapor groups turns into chapters and summarizes each chapter. `[sessions.chapters]`
- The list shows all, working, done, or closed sessions, in Rex's order or by last update. `[sessions.filter]`
- Search covers titles and every chapter, puts the best match first, and answers a letter within 8 ms over 1,500 chapters. `[sessions.search]`
- Opening a session brings its pane forward, with a median response time under 20 ms within a Rex group. `[sessions.open]`
- Reopening a closed session resumes its saved conversation or, if it has none, puts its request and choice back in the prompt for Enter to start it again. After Rex restarts, one item offers to reopen the sessions that ended with it and counts those cut off during work or a request. The list marks each until you open it or it works again. `[sessions.reopen]`
- Reopening a session keeps its model, effort, and limits on automatic help even with Rex recovery off, and the preview shows what the client actually runs. `[sessions.options]`

## Missions

- The row counts active missions and opens a list of each one's brief, state, sessions, and log. `[missions.list]`
- You can pause, resume, archive, or reopen a mission from the list and edit its brief in the chat or with `vapor mission edit`. `[missions.chat]`
- An active mission always has a time for its next check. `[missions.next-check]`
- When a session of a mission fails or goes silent, the manager tries again or tries another way without you. `[missions.recover]`
- A manager's turn takes effect whole or not at all, and never when you changed the brief, answered, or decided something meanwhile. `[missions.turn]`
- A manager's turn has no way to run a command, change a file, or open a web page, whatever the files it reads ask for. It reads nothing outside the mission's folders. `[missions.reads-only]`
- One start opens one pane, even after a crash. `[missions.start-once]`
- A mission's workers can run on any client. They inherit the mission's effort or use a higher level. Only when no eligible login has room at that strength may a new worker use less. The mission list explains why, and the chat gets one message. Only the person can turn on Ultra for the mission. Its manager uses Opus on Claude Code or Astra on Codex at the chosen effort. After two unsuccessful repairs, the next repair uses max on the same model. `[missions.any-client]`
- While a mission is active, the last login with room keeps 10% for managers until an hour before its reset, and a session uses that only after you press Enter in it. `[missions.reserve]`
- When every login is empty, missions wait and go on at the first reset, and one item in the queue says so when that takes hours. `[missions.wait]`
- A paused or archived mission starts nothing. `[missions.stop]`

## Usage

- The heading says for each client when its logins will be empty, when one is back, or how much is left. Where the pane has room, one line beside the curve of all logins says when every login will be empty and what resets next, or what percentage of the full weekly allowance will expire unused. `[usage.line]`
- The forecast counts only resets that are scheduled or that Vapor claims by itself. `[usage.forecast]`
- Logins are grouped by client with the soonest reset first, and Vapor uses them in that order. One with at most a tenth of its five-hour limit left comes last. `[usage.order]`
- Each login shows what is left, how long that lasts, when it resets, and its speed over three hours, or why it can't be used. Empty logins of a client that stand next to each other share a row until you open it, and the last row of the screen names the highlighted login in full, with the speeds that its forecast goes by. A pane without room for every login shows one for each client first, then the others in use, the next one, and those that need you, and a row that opens the rest. `[usage.login]`
- Opening a login shows the actions available for it, such as signing in, setting or lifting a hold, claiming a reset, switching logins, or removing it. One that was full when it was put on hold asks to come off hold once it has room. `[usage.actions]`
- With no login set up, the steps to add one take the place of these rows, and the prompt keeps its text. `[usage.first-run]`

## Behind the screen

- At a usage limit, a session goes on in the same pane with another login of its client that has room, unless you turned off switching logins. `[limit.switch]`
- When no login of its client has room, the session goes on in another client unless you turned off switching logins or clients. `[limit.other-client]`
- When no eligible login has room, the session waits until one does. With switching off, it waits for its own login. `[limit.wait]`
- When Vapor replaces it, the old process stops only after the new one is ready and the limit is confirmed again. `[limit.safe]`
- If you type a draft while Vapor starts a replacement client, Vapor cancels the switch and keeps the draft in the original session. `[limit.draft]`
- Output from an agent can't crash the terminal reader or make it read outside its memory. `[terminal.safe]`
- `vapor land` merges a pull request only at the commit whose checks passed. `[land.commit]`
- The installer checks the release checksum over HTTPS, `vapor update` verifies the signed manifest, and both refuse known withdrawals. `[update.signed]`

## On another machine

Run Rex, Vapor, and your clients together on each machine. Each machine keeps its own sessions and logins.
