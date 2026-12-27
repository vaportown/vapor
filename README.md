# Vapor

Run Claude Code, Codex, Antigravity, and OpenCode from one prompt. Vapor starts each agent in its own [Rex](https://www.superlogical.com/rex) pane, shows which ones need an answer, and says when your usage will run out.

[Install Vapor](#install) with one coding client. See the [Vapor documentation](https://vapor.town/docs) for each tool. [Try a first session](#start-a-session) or [build from source](#build-from-source).

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/images/screen-light.png">
  <img alt="Vapor in a wide Rex pane. At the left, the prompt, four requests, the sessions, missions, and the usage of nine logins. One session is highlighted. At the right, its chapters and last steps, with the lines of code it changed." src="docs/images/screen.png">
</picture>

Claude Code can keep working while you answer Codex. [Open the same Rex pane](https://www.superlogical.com/rex/docs/linux/remote-access) on another Mac, iPhone, or iPad. The agents run on the computer where you started them.

## Install

Vapor is free to use. Model providers may charge for a subscription or API usage.

You need a Mac with Apple silicon, or Linux on x86-64 or ARM64. Install [Rex](https://www.superlogical.com/rex/docs/installation) and a coding client there. Use a Claude Code, Codex, or Antigravity login or a [local connection](#use-an-api-or-cloud-account). OpenCode can use a local model.

On Apple silicon with macOS 15 or later, you can [set up Vapor for Mac](https://vapor.town/docs/mac-app) and open it from the menu bar.

The installer includes [Vapor Field](#share-a-decision-between-agents) and [Vapor Trail](https://vapor.town/trail). The Homebrew formula for Vapor omits Trail. [Vapor Grid](#queue-commands-across-terminals) and the [Vapor Browser](#finish-a-step-in-browser) Mac app have separate installers.

### Ask your agent

```text
Use https://vapor.town/docs#install to check for Rex, Vapor, and my coding client on this machine. Reuse working installations. Show me what is missing and the next step. Ask before installing software or starting a service. Leave sign-in to me.
```

### Install by hand

For Claude Code, Codex, or Antigravity, run this in your project to install the [published release](https://github.com/vaportown/vapor/releases) and open setup.

```sh
curl -fsS https://vapor.town/setup | sh
```

For OpenCode or to install without opening setup, use this command instead.

```sh
(setup=$(curl -fsSL https://vapor.town/install.sh) && sh -c "${setup:?}" sh)
```

Both commands use the same installer. It checks the release against the withdrawal list from vapor.town. If it can't read the list, try again later. It downloads the archive and its SHA-256 checksum over HTTPS and checks that they match. The first install relies on those checks. Later, `vapor update` verifies the release manifest's signature.

The default install directory is `~/.local/bin`. If your shell cannot find Vapor, run `export PATH="$HOME/.local/bin:$PATH"` and try `vapor --version`.

For [OpenCode](docs/opencode.md), run `vapor opencode` to set up Ollama or OpenRouter. If the installer printed a path to Vapor, add `opencode` after that path. Then run `vapor`, press Tab to choose your OpenCode model, and [start a session](#start-a-session).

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
- **Check usage.** A forecast such as `Codex ~Sat 11am` estimates when you’ll run out. [At a limit](#at-a-usage-limit), Vapor can switch logins or wait in the same pane.
- **Keep a job running.** Give a [mission](docs/missions.md) a brief. Its manager starts agents, checks their work, and tries another approach when a worker fails.

### Choose a model and folder

Press Tab for models, Shift+Tab for effort, and Up for earlier prompts. Each session keeps its own model, including in Antigravity.

Run `vapor` in your project folder. An empty prompt takes that folder. From your home folder, the prompt keeps the last one you used. The heading above the prompt names the client, model, and effort that Enter will use, and the login that takes the session with what it has left. While your default has no room, the heading names an equal model that has, and the prompt says why.

Name a trusted project in a new prompt, such as `Fix the menu on orchard.test`. When Vapor shows **Auto · orchard.test**, Enter starts there. Esc brings back the previous folder. You can also describe the work. Vapor checks earlier prompts and tracked file names on this computer. A folder you choose takes priority.

Type `@` to see available names. If the list includes Sol, max, and the folder `api`, this prompt selects all three. Unknown names stay in the prompt.

```text
@sol @max @api fix the flaky upload test
```

The same list finds files in that folder, and their paths stay in the prompt. A `/` at the start lists commands, such as `/model`, `/effort`, `/mission`, and `/resume`. Any other word after it goes to the client, so `/review` works as it does there.

On a Mac with macOS 26 or later, press F2 and speak. Space pauses, Esc takes back what you said, and Enter starts the session after your last word. A program on your Mac [turns the sound into words](docs/voice.md).

Press `?` to see the keys. A click or a tap works too. [The guide](https://vapor.town/docs) lists the names.

To start Claude Code yourself, name it directly.

```sh
vapor claude
```

In a Rex pane, the session runs right there. In another terminal, it opens in a new tab in Rex, with the same folder and options. The tab has Rex's environment, so variables that you set in the other terminal don't come along. If `CLAUDE_CONFIG_DIR` or `CODEX_HOME` names a [separate login](docs/logins.md) or one that can be billed per token, the session runs in that terminal, on that login. Add `--here` to run any session in that terminal, for example over SSH. A command without a screen, such as `vapor claude -p`, runs where you type it.

`vapor claude --continue` opens the last conversation in this folder, whichever login has it. It runs with the model, effort, and ultracode setting that it last had. If a running session has that conversation open, Vapor starts nothing and says how to get there.

For a subscription session, your login pays for Claude Code even if your shell has `ANTHROPIC_API_KEY` or another key set. Claude Code, its hooks, and its MCP servers start without the key, and the commands that the agent runs get it. If `CLAUDE_CODE_OAUTH_TOKEN` is your only sign-in, run `vapor harness login claude` once. If you set `ANTHROPIC_BASE_URL` to another service or use a cloud provider, Vapor changes nothing.

Use `vapor codex` for Codex or `vapor agy` for Antigravity. [OpenCode](docs/opencode.md) uses Ollama or OpenRouter in place of a subscription. `vapor harness status` shows which logins have room.

### Use an API or cloud account

Run Codex, Claude Code, or Antigravity without a subscription. Run `vapor connections --help` to check whether your build supports connections. Choose a name, the model ID your provider offers, and a label for who pays. This example uses an environment variable named `WORK_API_KEY`. Supply its value through your credential manager.

```sh
vapor connections add work --source codex-api --model gpt-5 --payer Work --credential-env WORK_API_KEY
vapor connections show work
vapor codex --connection work
```

The first two commands run offline. The last opens Codex in this terminal and can incur charges. Use `vapor claude --connection NAME` or `vapor agy --connection NAME` for the other clients. On the Vapor screen, press Tab to choose a connection. The client needs the variable in the environment of the terminal or Rex pane that starts it.

| Client | Source | What to supply |
| --- | --- | --- |
| Codex | `codex-api` or `codex-provider` | `--credential-env` for the API key. For a Responses gateway, add `--endpoint` and `--provider`. |
| Claude Code | `claude-api` or `claude-gateway` | `--credential-env` for the API key. For a Messages gateway that accepts `x-api-key`, add `--endpoint`. |
| Claude Code | `bedrock`, `vertex`, or `foundry` | Use `vapor connections --help` for the profile, project, resource, and region options. |
| Antigravity | `agy-gemini` or `agy-adc` | Use `--credential-env` for a Gemini API key, or `--project` and `--location` for Application Default Credentials. |

Run `vapor connections bind work` in a project to select it for new sessions in that folder and its subfolders. The closest binding wins. `vapor codex` there uses `work`. A different client or connection stops before launch. Use `vapor connections unbind` in the same folder to remove the binding.

Vapor stores names and settings in `~/.config/vapor/connections.json`. An administrator can provide a root-owned `/etc/vapor/connections.json` that replaces it. This example defines one connection for anyone with the corresponding variable on that computer.

```json
{
  "version": 1,
  "connections": [
    {"id": "work", "source": "codex-api", "model": "gpt-5", "payer": "Work", "credential_env": "WORK_API_KEY"}
  ],
  "projects": []
}
```

Each session has its own client folder under `~/.config/vapor/connections/`. Vapor keeps sessions on that connection, leaves approvals to you, and skips automatic summaries and login switching. A client may ask you to complete setup for each new profile. Vapor never retries your prompt. Native clients and gateways can retry requests themselves. Reopening requires the same settings and a saved conversation. `vapor connections remove work` leaves the client files on disk.

For a managed binding, add a project such as `{"path": "/srv/payments", "connection": "work"}` to `projects`. Use the absolute, resolved path of a folder on that computer. Keep the file and its parent directory owned by root and writable only by root. To move a personal project, unbind it before the move and bind it again afterward.

The payer is a label. Your provider or gateway controls billing, spend limits, and access. A credential change can change the bill without changing the label. [Antigravity uses the quota project in the credentials file](https://antigravity.google/docs/business/authentication/) ahead of `--project`. Native clients and their tools can access local files and may inherit credentials. Use your organization's access controls for isolation.

**Ask your agent** to check which connections are configured and explain how to start one. Keep the key and the start with you.

### Logins and setup without the screen

A login is one subscription set up on this machine. Commands call it a harness. Two logins of the same subscription share its limits. See [Claude Code sign-in](docs/harness-sign-in.md) if a login is about to expire.

Switching Codex logins can change which `AGENTS.md` a session reads. Run `vapor doctor` to see what differs. [Keep a work login separate](docs/logins.md#keep-a-work-login-separate) to stop sessions moving to or from it.

To share a personal preference across Claude Code, Codex, and Antigravity, [check who can read it](docs/logins.md#share-a-preference-across-clients). The source build includes `vapor guidance`. Every login of a selected client can read matching instructions, including separate logins.

To set up Vapor without the screen, run these commands. If the client needs you to sign in, it handles that step itself.

```sh
vapor daemon install
vapor harness login claude
vapor doctor
```

`vapor doctor` names the fix for each problem it finds. On Linux without a systemd user session, run `vapord --state ~/.config/vapor/pool.json` in a second terminal in place of `vapor daemon install`, and leave it running.

Behind a proxy, run `vapor daemon install` in a shell that has your proxy and certificate settings, such as `HTTPS_PROXY`. The service keeps them, so run the command again when they change.

To allow switches between logins of the same client while keeping a session from moving to another client, run `vapor settings other-clients off` before starting a session. [Summaries](docs/settings.md) have their own switch.

### Permission requests

With **Approve routine permissions** on, the client's own review, a fixed rule, or a model on one of your logins can allow a request once. Requests involving money, secrets, or large deletions stay with you. Other requests that Vapor can't approve wait on the screen too. If Vapor can't read a request in full and with certainty, open the pane to answer it. For questions an agent sends with `vapor ask`, you can [answer from another terminal](docs/notifications.md).

A session in plan mode or a read-only sandbox stays there on every login and client. Vapor leaves its requests to you until you switch the mode.

Run `vapor codex --approvals off` to review requests yourself in one session. To [turn off automatic approvals](docs/settings.md) across sessions, run `vapor settings approve-permissions off`.

### Finish a step in Browser

On a Mac with [Vapor Browser](https://vapor.town/browser#example), choose **Open browser** under **Needs you**. This brings the window forward on the Mac running Browser. Check the profile and site before you type. Choose **Return to agent** after signing in, or **Send selection** after picking an element. The request stays in Vapor until you finish or cancel.

### Read the screen

At 92 columns, a preview opens on the right for the row you point at. For a session, it shows what the agent is doing, its chapters, and its last steps. For a login, it shows the curves of its limits and the sessions that use it. At 219 columns, two sessions fit side by side, and taller panes also show their recent activity.

The [usage guide](https://vapor.town/docs#usage) explains the forecast, reset times, and how much of a weekly allowance may expire unused. [Vapor Trail](https://vapor.town/trail) shows what past sessions used at reference API prices.

### At a usage limit

At a subscription limit, Vapor claims the login's free reset if at least a third of a week comes back and the next reset is more than a day away. Otherwise it moves the session to another login of the same client, soonest reset first. If none has room, Vapor claims a free reset there or tries another client. With nothing left, the session waits, shows which login is back first, and goes on by itself. You can [turn off claims or switching](docs/settings.md) separately. With switching off, the session waits for its own login. A session on a [separate login](docs/logins.md) stays there, too. OpenCode sessions stay with the model you chose.

Claude Code can go on with paid credits once a login is full. Vapor stops that turn while no tool runs, and the session moves or waits. After that, only a message that you send yourself uses credits. No session moves by itself to a login that shows no limits, because that one can be billed per token, unless you have no other. A new session starts there only if you choose **New session** on its page under **Usage**, name its folder in the terminal, or have no other login of its client that is signed in. Claude Code's fast mode costs extra too. A session starts with it off, even if you left it on before. Type `/fast` to turn it on.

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

### Leave the next decision with a mission

Use a [mission](docs/missions.md#choose-what-wakes-the-mission) when work must continue after you close the session. With matching builds of the CLI and daemon from this source, preview a five-day assignment from the project folder.

```sh
vapor mission create "Check the example tests. Fix failures in a branch. Report the evidence. Leave publishing to me." --every 6h --judge --for 5d --preview
```

Read the folder and schedule. Remove `--preview` to start. Every six hours the manager checks for a reason to assign work. At five days Vapor pauses new assignments and sends a progress report. For a timer that wakes your open session, use a monitor.

### Watch a schedule or GitHub run across switches

Client-side timers and loops stop when a session switches logins or clients at a usage limit. Register a workflow run or recurring check with [`vapor monitor`](docs/monitors.md) so `vapord` keeps watching across switches and restarts, then wakes whichever harness runs the session next.

```sh
vapor monitor add --github-run owner/repo#123456 "Report any failed job."
vapor monitor add --every 10m --max-checks 24 --key release-review "Check release status."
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

With a daemon of the same version running, `./target/debug/vapor --here` opens the screen in the Rex pane you are in.

### Preview a layout before applying it

For a desktop window, install the matching [Mac app](docs/mac-app.md#build-and-install) or set up [GTK and VTE on Linux](docs/session-layout.md). Then run `./target/debug/vapor desktop`. On a Mac, press Command+Return to move the running screen between the menu bar and a full window.

Press Ctrl+O to [preview session rows](docs/session-layout.md). You can also compare sample rows without opening your sessions or changing your settings.

```sh
./target/debug/vapor layout preview checks --size 60x30 --size 80x30 --json
```

At 60 columns, the count replaces the model name. At 80, both fit. Press M in the preview to keep the model name, even if the count has to disappear.

Read [the product spec](SPEC.md) for the behavior under test and [the contributor guide](AGENTS.md) for crate ownership, verification, and landing.

## License

Vapor is source available under [FSL-1.1-MIT](LICENSE).
