# Vapor

Run Claude Code, Codex, Antigravity, and OpenCode from one prompt. Vapor opens each agent in its own [Rex](https://www.superlogical.com/rex) pane and shows which ones need an answer. Use a subscription login, [an API key or cloud account](#use-an-api-or-cloud-account), or both.

[Install Vapor](#install) with one coding client. See the [Vapor documentation](https://vapor.town/docs) for each tool. [Try a first session](#start-a-session) or [build from source](#build-from-source).

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/images/screen-light.png">
  <img alt="Vapor in a wide Rex pane. At the left, the prompt, four requests, the sessions, missions, and the usage of nine logins. One session is highlighted. At the right, its chapters and last steps, with the lines of code it changed." src="docs/images/screen.png">
</picture>

Claude Code can keep working while you answer Codex. [Open the same Rex pane](https://www.superlogical.com/rex/docs/linux/remote-access) on another Mac, iPhone, or iPad. The agents run on the computer where you started them.

## Install

Vapor is free to use. Model providers may charge for a subscription or API usage.

You need a Mac with Apple silicon, or Linux on x86-64 or ARM64. Install a coding client there. For the Vapor screen, also install [Rex](https://www.superlogical.com/rex/docs/installation). OpenCode can use a local model.

For an API key or cloud account, [check for connections](#use-an-api-or-cloud-account) before installing. The source build supports them. You can start a connection in your terminal without Rex or a subscription.

On Apple silicon with macOS 15 or later, you can [set up Vapor for Mac](https://vapor.town/docs/mac-app) and open it from the menu bar.

The installer includes [Vapor Field](#share-a-decision-between-agents) and [Vapor Trail](https://vapor.town/trail). The Homebrew formula for Vapor omits Trail. [Vapor Grid](#queue-commands-across-terminals) and the [Vapor Browser](#finish-a-step-in-browser) Mac app have separate installers.

### Ask your agent

```text
Use https://vapor.town/docs#install to check for Rex, Vapor, and my coding client on this machine. Reuse working installations. Show me what is missing and the next step. Ask before installing software or starting a service. For API or cloud access, check whether this copy supports connections. Leave sign-in, credentials, and session starts to me.
```

### Install by hand

For a Claude Code, Codex, or Antigravity subscription, run this in your project to install the [published release](https://github.com/vaportown/vapor/releases) and open setup.

```sh
curl -fsS https://vapor.town/setup | sh
```

For OpenCode or to install without opening setup, use this command instead.

```sh
(setup=$(curl -fsSL https://vapor.town/install.sh) && sh -c "${setup:?}" sh)
```

Both commands use the same installer. It checks the release against the withdrawal list from vapor.town. If it can't read the list, try again later. It downloads the archive and its SHA-256 checksum over HTTPS and checks that they match. The first install relies on those checks. Later, `vapor update` verifies the release manifest's signature.

The default install directory is `~/.local/bin`. If your shell cannot find Vapor, run `export PATH="$HOME/.local/bin:$PATH"` and try `vapor --version`.

For [OpenCode](docs/opencode.md), run `vapor opencode` to set up Ollama or OpenRouter. If the installer printed a path to Vapor, add `opencode` after that path. For guided setup of [local open models](docs/local-models.md) in Ollama, run `vapor local setup`. Then run `vapor`, press Tab to choose your OpenCode model, and [start a session](#start-a-session).

## Choose a model for each client

With all three subscriptions available, Home starts with Astra in Codex. Run `vapor`, press F4, then press N for **New sessions**. Choose your subscription order under **Home starts with**. The default is Codex, Claude Code, then Antigravity. Pick a model for each client or [set the same defaults in one file](docs/settings.md#use-a-file-instead).

Check what a new session would use in the current folder without sending a prompt.

```sh
vapor connections here
```

A subscription uses your model preference. A connection uses its own model and payer. If your download lacks **New sessions**, [build from source](#build-from-source).

## Use an API or cloud account

Keep your subscription for personal work and use a work API key for one session. You can also use connections without any subscription. A connection is a name for one client, model, and payer label on this computer.

```sh
vapor connections --help
```

If your download lacks a command below or you haven’t installed Vapor, [build from source](#build-from-source). Use the full path to `target/debug/vapor` in place of `vapor` below. If help only lists setup with flags, [use the examples for your client](docs/connections.md#add-a-connection-with-flags).

If your administrator supplies connections, run `vapor connections list` to choose one. To set up your own, run this in your terminal.

```sh
vapor connections add
```

Choose Codex, name the connection `work`, and enter a model ID your provider offers. Use `Work` as the payer label. Enter the **variable name** `WORK_API_KEY`. Keep the key in your credential manager. Saving starts no session and changes no folder rules.

| What you want | What to do |
| --- | --- |
| Check what each client would use | Run `vapor connections here` in your project. This starts nothing. |
| Start one session on the work API | Run `vapor codex --connection work` in a terminal that has the variable. Your provider may charge for usage. |
| Use work for Codex across projects | Run `vapor connections default work`. Then `vapor codex` uses it where no folder rule applies. Undo with `vapor connections forget codex`. |
| Use a subscription once | Run `vapor codex --subscription` where your folder and administrator allow it. |
| Require work for a project | Run `vapor connections bind work` there. It also applies in subfolders. Run `vapor connections unbind` in the same folder to remove that rule. |

With no rule or default, `vapor codex` uses a login unless your administrator requires connections. A [team can require connections](docs/connections.md#configure-a-managed-computer) and choose a different default for each client.

At a limit, a subscription can switch logins. It never switches to a connection. A connection stays on its selected source. The payer label is a reminder. Only your provider or gateway can confirm billing.

[Set up Codex, Claude Code, or Antigravity](docs/connections.md) with flags, a gateway, cloud credentials, or an administrator’s configuration. On Home, press Tab and choose the connection by name. Enter keeps the choice and leaves your draft in the prompt. Esc in the picker restores the previous one. Press Enter again to start the session. Press Ctrl+S to [remember your choice](docs/connections.md#remember-a-connection-for-one-client). Review the payer and confirm without sending.

**Ask your agent**

```text
Check what a new Codex session would use here. Tell me whether a folder rule or a default applies. Show me the model and payer label for a connection, or show my options. Don’t read credentials, change settings, or start a client.
```

## Add your logins

If setup did not open, run `vapor` in your project folder. Use the command the installer printed if your shell finds another copy. Press Enter to add the logins Vapor found. To add one, press Down to choose a client, then Enter. Adding a login starts a service that runs while you are logged in to the computer.

After you add a login, review [what Vapor does by itself](docs/settings.md). If the choices are out of view, Enter shows them. Press Enter on **Keep these** to save them. To change them later, open **Settings** under **Usage** or run `vapor settings` outside an agent session.

Setup selects **Run Vapor Shepherd**. Keeping it starts scheduled health checks that use your login allowance. Turn it off before confirming if you only want to run checks by hand.

Before you send a prompt, check [which requests Vapor can approve](#permission-requests). Routine approvals can include a push or deployment.

## Start a session

Try a question about the project you’re in. Type this at the Vapor prompt and press Enter.

```text
How do I run one test here? Show me the command without running it or editing files.
```

The agent starts in its own pane. Press Enter on “Started” to see the answer. To find it later, press Ctrl+F and search for a word in its title or a chapter. Tap a live session or press Enter to read the latest response and reply. Press Ctrl+R to open its pane in Rex. Press `?` at an empty prompt to see the keys.

Run `vapor` to return to the screen in Rex. Use `vapor --here` for the current terminal.

- **Answer an agent.** Vapor checks that the pane shows the same request before sending your answer.
- **Find a session.** Search titles and [chapter summaries](docs/prompt-history.md), including those of closed sessions. After a Rex restart, Vapor offers to reopen sessions that ended with it.
- **Pick up a request.** Open the session or mission to see what’s blocking it and what to try next. [Keep the review when you hand off the work](docs/work.md).
- **Find unfinished work.** [Vapor Shepherd](docs/missions.md#find-unfinished-work-with-vapor-shepherd) can flag a closed Rex pane with uncommitted changes. In a trusted project, run `vapor shepherd sweep --dir .` once without starting a mission.
- **Check usage.** Each client’s percentage tells you how much quota is left. A time labeled `empty` estimates when it may run out. [At a limit](#at-a-usage-limit), Vapor can switch logins or wait in the same pane.
- **Keep a job running.** A [mission](docs/missions.md) continues after you close the session. For a reminder in the open conversation, use a [monitor](docs/monitors.md).

### Choose a model and folder

Press Tab for models, Shift+Tab for effort, and Up for earlier prompts. After you choose a model, press Enter or keep typing to return to your draft. Each session keeps its own model, including in Antigravity.

Run `vapor` in your project folder. An empty prompt takes that folder. From your home folder, the prompt keeps the last one you used. Check the heading before sending. For a subscription, it shows the model, effort, and login. When that login has no room, Vapor can suggest another. For a connection, check the model and payer label. Press Tab to choose between them.

Name a trusted project in a new prompt, such as `Fix the menu on orchard.test`. When Vapor shows **Auto · orchard.test**, Enter starts there. Esc brings back the previous folder. You can also describe the work. Vapor checks earlier prompts and tracked file names on this computer. A folder you choose takes priority.

Type `@` to see available names. If the list includes Sol, max, and the folder `api`, this prompt selects all three. Unknown names stay in the prompt.

```text
@sol @max @api fix the flaky upload test
```

The same list finds files in that folder, and their paths stay in the prompt. A `/` at the start lists commands, such as `/model`, `/effort`, `/mission`, and `/resume`. If `/model` doesn't know the name you type after it, Vapor says so and keeps your draft until you press Enter again. Any other word after `/` goes to the client, so `/review` works as it does there.

On a Mac with macOS 26 or later, press F2 and speak. Space pauses, Esc takes back what you said, and Enter starts the session after your last word. A program on your Mac [turns the sound into words](docs/voice.md).

Drag over your prompt, or hold Shift and press the arrow keys, to select text. Ctrl+C copies it, Ctrl+X cuts it, and Ctrl+Y puts back what you cut or copied last. Every text input works this way.

Press `?` to see the keys. A click or a tap works too. [The guide](https://vapor.town/docs) lists the names.

To start Claude Code on a login, use a folder where subscriptions are allowed. If you have a connection default, add `--subscription` to these client commands.

```sh
vapor claude
```

In a Rex pane, the session runs right there. In another terminal, it opens in a new tab in Rex, with the same folder and options. The tab has Rex's environment, so variables that you set in the other terminal don't come along. If `CLAUDE_CONFIG_DIR` or `CODEX_HOME` names a [separate login](docs/logins.md) or one that can be billed per token, the session runs in that terminal, on that login. Add `--here` to run any session in that terminal, for example over SSH. A command without a screen, such as `vapor claude -p`, runs where you type it.

`vapor claude --continue` opens the last conversation in this folder, whichever login has it. It runs with the model, effort, and ultracode setting that it last had. If a running session has that conversation open, Vapor starts nothing and says how to get there.

For a subscription session, your login pays for Claude Code even if your shell has `ANTHROPIC_API_KEY` or another key set. Claude Code, its hooks, and its MCP servers start without the key, and the commands that the agent runs get it. If `CLAUDE_CODE_OAUTH_TOKEN` is your only sign-in, run `vapor harness login claude` once. If you set `ANTHROPIC_BASE_URL` to another service or use a cloud provider, Vapor changes nothing.

Use `vapor codex` for Codex or `vapor agy` for Antigravity. [OpenCode](docs/opencode.md) uses Ollama or OpenRouter in place of a subscription, and `vapor local setup` configures an [offline Ollama model](docs/local-models.md) for OpenCode, question hints, and zero-cost session summaries. `vapor harness status` shows which logins have room.

### Logins and setup without the screen

A login is one subscription set up on this machine. Commands call it a harness. Two logins of the same subscription share its limits. See [Claude Code sign-in](docs/harness-sign-in.md) if a login is about to expire.

Switching Codex logins can change which `AGENTS.md` a session reads. Run `vapor doctor` to see what differs. [Keep a work login separate](docs/logins.md#keep-a-work-login-separate) to stop sessions moving to or from it.

Share a preference once across Claude Code, Codex, and Antigravity. The source build lets you [preview what a login can read](docs/logins.md#share-a-preference-across-clients) with `vapor guidance --for LOGIN`. New logins of a selected client receive matching preferences automatically. **Keep separate** turns off future reads.

To set up Vapor without the screen, run these commands. If the client needs you to sign in, it handles that step itself.

```sh
vapor daemon install
vapor harness login claude
vapor doctor
```

`vapor doctor` names the fix for each problem it finds. On Linux without a systemd user session, run `vapord --state ~/.config/vapor/pool.json` in a second terminal in place of `vapor daemon install`, and leave it running.

To allow switches between logins of the same client while keeping a session from moving to another client, run `vapor settings other-clients off` before starting a session. [Summaries](docs/settings.md) have their own switch.

### Permission requests

On an API or cloud connection, you answer permission requests yourself.

With **Approve routine permissions** on, the client's own review, a fixed rule, or a model on one of your logins can allow a request once. Requests involving money, secrets, or large deletions stay with you. Other requests that Vapor can't approve wait on the screen too. If Vapor can't read a request in full and with certainty, open the pane to answer it. When an agent asks with `vapor ask`, the question appears in the last rows of its pane. Press Ctrl+Q to answer there, use **Needs you**, or [answer from another terminal](docs/notifications.md).

A session in plan mode or a read-only sandbox stays there on every login and client. Vapor leaves its requests to you until you switch the mode.

Run `vapor codex --approvals off` to review requests yourself in one session. To [turn off automatic approvals](docs/settings.md) across sessions, run `vapor settings approve-permissions off`.

### Finish a step in Browser

On a Mac with [Vapor Browser](https://vapor.town/browser#example), choose **Open browser** under **Needs you**. This brings the window forward on the Mac running Browser. Check the profile and site before you type. Choose **Return to agent** after signing in, or **Send selection** after picking an element. The request stays in Vapor until you finish or cancel.

### Read the screen

Scroll **Sessions** and **Missions** separately. Each card gives the title and latest update up to two lines each. Tap a card or press Enter to read more. Esc brings you back to that card.

- **Below 92 columns**, both grids share the space under the prompt. Open a card to fill the pane. Tap the usage chart or the daily token count to see the logins. Press Esc to close the list.
- **From 92 columns**, both grids move to the right. Press → from an empty prompt to reach them. Opening a card replaces the grids with its details.
- **From 219 columns**, the middle column shows the item you point at. The grids stay on the right.

Tap the arrow beside a heading or press Ctrl+L to fold or expand that list. On a phone, tap **Sessions**, **Missions**, or **Usage** at the bottom to give that list the space under the prompt.

Drag over an answer, a mission, or a row of a list to copy its text. A command that wraps over several rows is copied as one line.

Under **Usage**, **Agents** counts who’s working on each login. It includes active mission workers, managers, and the subagents Vapor can see. An idle session can stay open with no agents working. Select a login to see its open sessions. After three hours of continuous readings, the forecast gives more weight to the last hour when the number of working agents and the rate of use rise or fall together.

The percentage beside each client tells you how much quota its logins have left. **Limit** estimates when sessions may hit a limit on that client. A five-hour limit can interrupt work even with plenty of the week left.

On a login’s row, **empty** estimates when that allowance may run out. **Ready** tells you when the login can take work again. **Resets** gives the next scheduled reset for a login expected to last.

The curve shows how much quota the logins have left together. **Sessions may pause** marks the time when sessions may run out of logins they can use. The range ends when the first login can take work again. A later rise on the curve means more quota becomes available then. The [usage guide](https://vapor.town/docs#usage) explains the forecast, reset times, and how much of a weekly allowance may expire unused.

Open a session to see its fuel use below the latest exchange or in **Activity**. Each bar shows how much the session and its helpers used in that interval, up to the last seven days. One fuel is one US cent at API prices. Vapor marks switches and requests that needed you. It says “at least” when it can price only part of the record. [Missions](docs/missions.md#see-what-a-mission-used) show daily totals. [Vapor Trail](https://vapor.town/trail) shows what past sessions used at reference API prices.

### At a usage limit

Vapor never switches to a saved [connection](docs/connections.md) at a limit. If the API or cloud service refuses a request, you decide whether to retry.

[Paid fallback through OpenCode](docs/opencode.md#continue-in-opencode-at-a-subscription-limit) starts off. If you enable it and all three subscriptions are full, Home asks before spending. An interrupted personal session can continue automatically with Mistral 5 Flash. Vapor counts the OpenRouter charges toward your weekly limit on this computer.

At a subscription limit, Vapor claims the login's free reset if at least a third of a week comes back and the next reset is more than a day away. Otherwise it moves the session to another login of the same client, soonest reset first. If none has room, Vapor claims a free reset there or tries another client. With nothing left, the session waits, shows which login is back first, and goes on by itself. You can [turn off claims or switching](docs/settings.md) separately. With switching off, the session waits for its own login. A session on a [separate login](docs/logins.md) stays there, too. OpenCode sessions stay with the model you chose.

Claude Code can go on with paid credits once a login is full. Vapor stops that turn while no tool runs, and the session moves or waits. After that, no turn goes on with credits until you press Enter in the conversation yourself. In an agent's transcript, Esc can stop the agent, so Vapor waits until you return to the main conversation. With a draft that you wrote during an answer, Vapor waits until Claude Code shows that the turn runs. No session moves by itself to a login that shows no limits, because that one can be billed per token, unless you have no other. A new session starts there only if you choose **New session** on its page under **Usage**, name its folder in the terminal, or have no other login of its client that is signed in. Claude Code's fast mode costs extra too. A session starts with it off, even if you left it on before. Type `/fast` to turn it on.

A Claude Code or Codex session opens the same conversation on the next login of its client, in the folder or worktree where it works. A folder that you added with `/add-dir` or `--add-dir` goes along until you take it out. Vapor asks it to continue a turn that was cut off, then sends the messages that waited in Claude Code. Codex sends its waiting messages itself before the switch. While it holds one back, Vapor waits and tells you. Vapor types nothing after a finished answer. If the conversation doesn't open, or Codex refuses it there, and on every other switch, a new conversation starts in the same pane. Review its handoff before relying on context from the previous client. If you type a draft while the replacement starts, Vapor cancels the switch and leaves your text in the original session.

In a new conversation, the client goes on with the work that was cut off. After a finished answer or an open question, it recaps instead. If Vapor couldn't read the old conversation, **Needs you** says so, and you tell the new client what to do next.

A login can ask a question when it starts, such as whether to trust its hooks. Vapor leaves the answer to you and tries the next login. If none takes over, the session names the question and the command that opens that login.

Reviews of requests, mission managers, and the summaries that you allow run on your own logins and count against their limits.

### Report a problem

Press `?` at an empty prompt, then Ctrl+B. Read the draft offline. Press Esc to cancel or Enter to edit it on GitHub. If the shortcut is missing, [open an issue on GitHub](https://github.com/vaportown/vapor/issues/new).

In builds with the shortcut, `vapor bug` prints the draft link even if the service won’t start. An agent can read the same draft with `vapor bug --json`. It includes the Vapor version, operating system, and architecture. Review the public text before you submit it. [Report security problems privately](https://github.com/vaportown/vapor/security/policy).

## Work with an agent

Run `vapor guide` for [the instructions available inside a session](docs/agents.md). Use `vapor land` to [watch GitHub checks](docs/landing.md). Save a stopping point for each repository and base branch with `vapor land preference`. A merge requires a separate request. The [event log](docs/events.md) distinguishes a request someone saw from one they answered.

### Keep a review through a handoff

Ask your agent in a session or a mission.

> Fix the upload retry. Have a second session check that two timeouts produce one upload. Track the review with Vapor and stop at a reviewed draft.

Run `vapor work` to see open requests. A new commit needs a new review. You can [transfer the request](docs/work.md#change-who-follows-up) to a mission when you want its manager to keep it moving.

### Choose a mission or a monitor

Should closing this conversation end the check? Suppose a beta build is waiting for review.

| Ask your agent | Use | If you close the session |
| --- | --- | --- |
| Remind me here in 15 minutes to check the review. | [Monitor](docs/monitors.md) | The reminder ends. Switching logins keeps it. |
| Check every six hours until the build passes. Report changes. | [Mission](docs/missions.md#choose-what-wakes-the-mission) | Workers can keep checking and recording results in the mission log. |

For the second request, suppose your project has a read-only `./beta-status` command. Preview the assignment in that folder with matching builds of the CLI and daemon.

```sh
vapor mission list
vapor mission create "Run ./beta-status 42. Report changes or access errors. Finish only when the review says approved. Never submit a build." \
  --every 6h --for 6d --until-done --preview
```

Check the folder and schedule. If no mission covers this build, remove `--preview` to start. The manager can finish the mission on proof of approval. If review takes six days, Vapor pauses new assignments and reports progress.

To [wait for one GitHub Actions attempt](docs/missions.md#wait-for-one-result-and-keep-other-work-moving) and keep checking a file independently, name each source. Use the run ID and attempt number from your workflow.

```sh
vapor mission create "Review attempt 2 and check the examples when the guide changes." --wait 'build=github_run:owner/repo#42@2' --watch guide=file:README.md --for 5d --preview
```

The manager can cancel a wait, follow another attempt of the same run, or set a timeout. Inspect pending conditions and the evidence for each objective with `vapor mission show ID --json`.

For the first request, set one reminder inside the session.

```sh
vapor monitor add --in 15m --key beta-reminder "Remind me here to check the beta review."
```

### Share a decision between agents

Look up a file before a second agent edits it. [Vapor Field](https://vapor.town/field) shows who reserved it, the current decision, and any session chapters that explain it.

```sh
vapor field ask "When should uploads retry?"
vapor field find --file src/upload.rs
```

To [replay a project check](docs/field.md#replay-a-project-check), run `vapor field checks` in this repository. Review the example that failed, the control, and the exact test names. You can require these tests for [one request](docs/work.md#require-a-project-check) or [a mission](docs/missions.md#require-a-passing-test-before-a-mission-finishes).

Git worktrees share one board on this computer. Check suggestions against your branch. Commit rules that other clones need. For a board without Rex or a running Vapor service, [install the standalone command](docs/field.md#use-field-on-its-own).

### Queue commands across terminals

Give commands that share an output folder the same lane. In a Node project with a test script, run this in two terminals. The second test waits for the first to finish.

```sh
vapor grid run --lane web -- npm test
```

[Install Vapor Grid](https://vapor.town/grid#install) separately on macOS or Linux. Vapor looks for `vapor-grid` on your path. On an Apple silicon Mac with Homebrew, install it and check the queue.

```sh
brew install vaportown/tap/vapor-grid &&
  vapor grid status
```

Use [named checks](https://vapor.town/docs/grid#checks) to save a command or let a trusted computer run it when yours is busy. Grid runs commands locally by default.

On Windows or without Vapor, use `vapor-grid` in place of `vapor grid`. The [Grid repository on GitHub](https://github.com/vaportown/vapor-grid) covers standalone setup.

## Update

With the default script installation, `vapord` checks for updates 2 to 10 minutes after it starts, then every 12 to 24 hours. It installs signed releases in the background. Your sessions keep running while `vapord` restarts. To get notifications without automatic installs, add this setting to `~/.config/vapor/config.toml`.

```toml
[update]
mode = "notify"
```

Run `vapor update --check` to see what's available and `vapor update` to install it. For a package manager, follow the instructions Vapor prints. If you installed as root or outside your home folder, rerun the installer.

If your release was withdrawn, `vapor update` switches to a saved installation and keeps your update settings. To undo an update and pause automatic installs, run `vapor update --rollback`. Both require a saved installation on disk and skip known withdrawals. If vapor.town is unavailable, the updater can use a signed release from GitHub, but it lacks the withdrawal list. A manual rollback could then select a withdrawn release.

If Vapor can't pause automatic installs, it tells you how to set `notify` by hand. After the next installation with `vapor update`, the daemon restores your saved mode on startup unless you changed it.

In its sessions, Vapor turns off Antigravity's own updater and Codex's question about updates. While you are signed in, `vapord` runs `agy update` and `codex update` in the background, at most every six hours. It updates only the copies that their own installers made. If you installed Codex another way, or chose a release, run `codex update` yourself. `vapor doctor` tells you if the last update failed.

## Usage data

After a notice at the first run, official releases send command names, their outcomes, the version, and the operating system to vapor.town. They also send crash reports. Usage data leaves out your prompts, terminal output, file names, and project names. The [privacy page](https://vapor.town/privacy) has the details. To turn off usage data and crash reports, run this command.

```sh
vapor telemetry disable
```

`DO_NOT_TRACK=1` does the same for the programs that inherit it.

## Build from source

Use stable Rust and a C compiler. On GNU/Linux, also install pkg-config and the SQLite development headers. These commands build the local programs and show the CLI help without replacing an installed release.

```sh
cargo build --locked --bin vapor --bin vapord
./target/debug/vapor --help
```

The build leaves any installed copy in place. To use this build from a different project, run `pwd` at the repository root and append `/target/debug/vapor` to that path. Use the full path for each command, including `connections --help`.

With a daemon of the same version running, `./target/debug/vapor --here` opens the screen in the Rex pane you are in.

### Open the desktop window

Run `./target/debug/vapor desktop` in a graphical session. To include the native overview in a source build, use Blood 0.0.29 and the checked-in lockfile.

```sh
(cd blood/policy && blood pkg fetch)
cargo build --locked --features vapor-home/desktop --bin vapor --bin vapord
./target/debug/vapor desktop --protocol
```

The last command prints `1` for the native overview and `0` for a terminal-only build. Both use the same Home screen for your sessions and drafts.

- On macOS, install the matching [Mac app](docs/mac-app.md#build-and-install). Press Command+Return to move the running screen between the menu bar and a full window.
- On Linux, use GTK 4, VTE for GTK 4, and PyGObject with `/usr/bin/python3`. On Ubuntu 24.04, install `python3-gi` and `gir1.2-vte-3.91`. In the overview, press Ctrl+F to find a session and Return to read the first result. Press Ctrl+Shift+F to filter the list by status. Use Ctrl+Alt+F to search the reader. While writing a reply or reviewing a message, Ctrl+F and the Find button search the reader too. Press Esc once to close Find. Press Ctrl+L to focus the prompt. Use Ctrl+C and Ctrl+V in text fields. Select part of a paragraph in the reader and press Ctrl+Alt+C to copy the whole block. In a wide window, use the buttons at the top to switch sections or read the latest answer and activity. Press Ctrl+K to open **Go to** at any width. Type a section name or part of a session title or folder in the current results. Use the arrow keys and press Return to choose. Press Ctrl+Shift+S to hide the sidebar. In **Needs you**, use **Requests** to choose the item you want to review. Check your draft with **Review prompt**. If Vapor offers **Review in terminal**, finish there. In the terminal, hold Shift while dragging to select text, then press Ctrl+Shift+C to copy. Ctrl+Shift+V pastes. After an update, reopen the window to use the updated desktop controls.

Read [the product spec](SPEC.md) for the behavior under test and [the contributor guide](AGENTS.md) for crate ownership, verification, and landing.

## License

You can use, modify, and distribute the code in this repository under the [MIT License](LICENSE), including in commercial products. Keep the copyright and permission notices with copies or substantial portions of the code.

For a published release, check the `LICENSE` file in its archive.
