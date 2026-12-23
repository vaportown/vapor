<p align="center">
  <a href="https://vapor.town">
    <img alt="Vapor" src="https://vapor.town/studio-icons/vapor.svg" width="80" height="80" />
  </a>
</p>

<h1 align="center">Vapor</h1>

<p align="center">
  Run Claude Code, Codex, and Antigravity on macOS or Linux. Vapor picks a subscription at launch and can start a fresh session in the same pane at a limit.
  <br /><br />
  <a href="#install">Install</a>
  ·
  <a href="#quickstart">Quickstart</a>
  ·
  <a href="#run-opencode-with-ollama-or-openrouter">OpenCode</a>
  ·
  <a href="#missions">Missions</a>
  ·
  <a href="#how-vapor-routes-sessions">How it works</a>
  ·
  <a href="#cli-reference">CLI</a>
  ·
  <a href="docs/agents-swift.md">Swift SDK</a>
  ·
  <a href="#documentation">Docs</a>
  ·
  <a href="#faq">FAQ</a>
  ·
  <a href="#limits">Limits</a>
  ·
  <a href="#vapor-suite">Suite</a>
  ·
  <a href="https://vapor.town/docs/getting-started">Guide</a>
  ·
  <a href="https://vapor.town">vapor.town</a>
</p>

<p align="center">
  <img alt="Vapor menu beside a terminal running Claude Code and Codex in split panes, with active sessions and 5-hour and weekly usage meters." src="docs/images/menu-and-terminal.png" width="100%" />
</p>

## How Vapor routes sessions

Vapor can choose the subscription with less weekly allowance left. Here's how to see which limit matters when you have two Claude Code subscriptions on one machine.

```sh
vapor harness status
vapor claude
```

You choose the client. The local service (`vapord`) selects an eligible subscription configured on this machine, called a **harness**.

Suppose both harnesses have half a week until reset. Both are healthy, idle, and eligible for a Frontier session, the tier requested by `vapor claude`. Use the default routing settings with no scheduled Mission work.

| Harness | Five-hour allowance used | Weekly allowance used |
| --- | ---: | ---: |
| A | 90% | 10% |
| B | 20% | 60% |

**Vapor picks B.** At 90% use of the five-hour allowance, A falls behind B. Change A's reading to 89% and Vapor picks A. With both harnesses below the five-hour threshold, A has more of its weekly allowance left than it needs to keep pace until reset.

A harness can rank first and miss out on a session. At 80% weekly use it cannot take another Frontier session. Vapor can also request a different tier to conserve fuel. [Follow the decision through the Rust code](https://vapor.town/blog/cross-platform-rust#host) or [run the five cases](crates/vapor/src/swap.rs) with `cargo test -p vapor --lib readme_claude_launch`.

- **At a limit**, Vapor checks that a replacement is ready before it stops the original client. A handoff can include up to 20 messages from you and the agent combined. [What reaches the next session](#rotation-at-a-quota-limit)
- **For parallel work**, `vapor dispatch` starts a session in [Rex](https://www.superlogical.com/rex). Vapor fills free slots in matching tabs before it reuses an exited pane. [How tabs fill](#rex-session-dispatch-and-routingtoml)
- **For a review**, `vapor land --no-merge` watches checks from a Vapor session. Use `vapor prs track` to keep following the change across restarts. [Compare 10 Git forge families](docs/forge-coverage.md)
- **For work that takes several sessions**, a [Mission](#missions) keeps the brief, and [Forum](#read-structured-forum-posts-in-the-terminal) keeps the decisions. The next session can pick up your answer.

Local use is free under [FSL-1.1-MIT](LICENSE). [Vapor Pro](https://vapor.town/pricing) ($10/month) links Macs and Linux hosts through Cloud Relay. [Where Vapor fits alongside coding agents](https://vapor.town/blog/above-the-harness)

## Install

Install Vapor where Claude Code, Codex, or Antigravity will run. Sign in through that client first. If this machine has a Vapor service, [update it](#update) using the original installation method.

For a new host, choose the CLI alone or the Mac app with the CLI. Both include the local service. The app also includes Vapor Browser.

### Ask your agent

<!-- watch[install.first-run] -->
```text
Set up the Vapor CLI from https://github.com/vaportown/vapor
on this machine. Check the OS, CPU, and any vapor on PATH.
Reuse a working install. Stop if another program owns that
name or this host needs an upgrade.
On a new supported host, download https://vapor.town/install.sh
to a temporary file. Stop on an error or an empty file.
Inspect the installer and ${VAPOR_INSTALL_DIR:-$HOME/.local/bin}.
Stop and show me any files or links it would replace.
Run it with sh. Leave out --open. Check the installed binary
with --version and DO_NOT_TRACK=1 for that command only.
Show me its path and how to open it. Leave service setup,
sign-in import, and shell configuration to me.
```

### Mac app and CLI

Use an Apple silicon Mac with macOS 14 or later. Opening a pane from the menu bar also requires Rex on macOS 15 or later.

```sh
curl -fsSL https://raw.githubusercontent.com/vaportown/vapor-mac/main/scripts/install.sh | sh -s -- --with-vapor
```

### CLI only

For Apple silicon Macs and Linux on x86-64 or ARM64, run this in a terminal.

```sh
(setup=$(curl -fsSL https://vapor.town/install.sh) &&
  sh -c "${setup:?}" sh --open)
```

<!-- claim[install.first-run] -->
The installer opens Vapor in the same terminal. On a new host, choose **Install and start** if the local service is missing. Choose **Find and import** to bring in your sign-ins. Vapor shows which subscriptions are ready and how to start a session. Run `vapor` to return, or `~/.local/bin/vapor` if the default install directory is missing from your search path.

On Linux x86-64, the installer selects the GNU build with glibc 2.39 or later and system SQLite. It selects the static musl build on older systems, on musl, or when SQLite is missing. Linux ARM64 uses the static build. [Archive selection and measurements](docs/mission-delivery.md#runtime-distribution)

**From Windows**, connect over SSH to a Mac or Linux host and run the commands there. Vapor 0.7.26 has no native Windows installer. A [Rex server on Windows](https://www.superlogical.com/rex/docs/windows/installation) can host panes, but [launching a Vapor session there requires more work](https://vapor.town/blog/cross-platform-rust#evidence).

[Set up the service and sign-ins by hand](#quickstart) if you skipped setup or installed a release without the guided steps.

<details>
<summary>Install paths, release verification, and source builds</summary>

The CLI installer puts `vapor`, `vapord`, and `vapor-plugin-host` in `~/.local/bin` by default. Set `VAPOR_INSTALL_DIR` to choose another directory. The receipt lives at `~/.config/vapor/install.json`.

<!-- claim[install.layout] -->
A per-user install keeps each release under `~/.local/share/vapor/versions/`. The commands link through `~/.local/share/vapor/current`, so one link switches them together. An install as root or outside your home directory writes separate files. Use the installer to update those files.

On Linux, if the default directory is absent, the installer checks for an absolute `XDG_CONFIG_HOME` or `XDG_DATA_HOME`. It appends `vapor` to the corresponding path.

The [release page](https://github.com/vaportown/vapor/releases/latest) includes `vapor-release.json`, its Ed25519 signature, and archives with GitHub build provenance. To verify an archive, replace `<archive>` with the downloaded file in `gh attestation verify <archive> --repo vaportown/vapor`.

To build the CLI and daemon from the default branch with stable Rust, run the following command.

```sh
cargo install --git https://github.com/vaportown/vapor.git vapor vapord
```

</details>

### Update

For an installation managed by Vapor, start with `vapor update --check`. It reports availability without installing anything. Run `vapor update` to confirm an installation.

<!-- claim[update.rollback] -->
Run `vapor update --rollback` to switch to the newest older release on disk that the update service hasn’t withdrawn. If Vapor can’t read the withdrawal list, it warns you and can select a withdrawn version. Automatic rollback requires a script installation with version folders and automatic updates turned on.

The daemon checks for updates every 12 to 24 hours after the initial check when background checks are enabled. A script installation with version folders defaults to `auto`, which lets it install a newer release in the background.

<!-- claim[update.restart] -->
When a release is pending, the daemon waits for a minute of idle checks before restarting. If a check finds a live session, a running trigger, or a landing that Vapor is advancing or cancelling, the wait starts over. Use `vapor daemon status` to see which version is running.

A session you started with `vapor claude`, `vapor codex`, or `vapor agy` moves to a newer installed release by itself. After it sits at an empty prompt for 30 seconds with no draft, menu, or pending message, the wrapper asks the new release whether it can take over, then replaces itself with that release in the same process. The client keeps running and redraws once. Dispatched sessions, Mission passes, and restored panes keep the release they started with. Moving needs a script installation with version folders on macOS or Linux, and a wrapper whose release can hand over a session.

In `~/.config/vapor/config.toml`, choose one mode under `[update]`. Add that section once if the file lacks it.

<!-- watch[update.interval] -->
| To | Use |
| --- | --- |
| Let Vapor download, verify, and install releases | `mode = "auto"` |
| Receive a notice and decide when to install | `mode = "notify"` |
| Stop background checks | `mode = "off"` |

The default channel is `channel = "stable"`. To try beta releases, set `channel = "beta"` in the same section.

<details>
<summary>Release checks, rollback, and package managers</summary>

- `vapor update` and its alias `vapor self-update` verify the signed manifest, archive size, and SHA-256 digest. They unpack into a new folder. The installer and updater share `~/.local/share/vapor/.update.lock`.
- Vapor keeps the current release, any newer releases, releases used by running daemons, and the two preceding releases. Use `--channel beta` to follow prereleases.
- Homebrew, npm, pip, and Cargo installations default to notifications. `vapor update` prints the package manager's command. Set `VAPOR_MANAGED_BY` to identify the manager. Interactive commands mention available updates at most once per day.
- The check contacts `vapor.town/api/update/check` and can fall back to the latest GitHub release. It sends the product, version, channel, operating system, architecture, and installation method.
- For staged releases, Vapor stores a random seed in its local update state so repeated checks use the same rollout bucket. A critical release or a version below the supported minimum skips the wait.
- `VAPOR_DISABLE_AUTOUPDATE=1` or a set `CI` variable stops background checks. `VAPOR_DISABLE_UPDATES=1` turns off all updates.
- A manual `vapor daemon restart` can interrupt work. It requests `--force` if the service reports a running job or cannot confirm it is idle. Older daemons may report sessions and leases without a complete job count.

</details>

## Quickstart

Finished setup? [Start a session](#start-a-session).

In the terminal where you installed Vapor, add the default install directory to your search path. Use your chosen directory if you changed it.

```sh
export PATH="$HOME/.local/bin:$PATH"
vapor --version
vapor daemon status
```

If the service is running, skip to [importing sign-ins](#import-your-sign-ins).

### Start the service

On macOS or Linux with a systemd user session, install the service once.

```sh
vapor daemon install
```

On Linux this writes `~/.config/systemd/user/vapord.service`. A user service can stop at logout. If you need it to run after logout, check whether your system allows lingering for your user.

On **Linux without a systemd user session**, open a second terminal and run the daemon there. The full path works even if that shell has a different `PATH`.

```sh
~/.local/bin/vapord --state ~/.config/vapor/pool.json
```

Leave it running and return to the first terminal.

### Import your sign-ins

<!-- watch[cli.doctor] -->
```sh
vapor harness import
vapor harness status
vapor doctor
```

Vapor checks the provider CLIs and local harness profiles. Repeat the import after signing in or switching logins. A sample import with one new harness and one familiar login looks like this.

```text
Claude (default) · claude · Added to the pool
Studio · codex · Already in the pool
```

Read the service status and harness counts in `vapor doctor`. The command can exit successfully with the service offline. Confirm your sign-in in the client itself.

### Start a session

Move into your project directory. To try Claude Code and answer the folder and permission prompts yourself, run the following command.

```sh
vapor claude --no-auto-approve --approvals off --permission-mode default
```

A bare `vapor claude` can approve the launch folder and enable automatic permission review. See [session supervision](#session-supervision) before choosing defaults. For another client, start with `vapor codex` or `vapor agy`. [Compare launch settings](https://vapor.town/docs/getting-started#quickstart).

Two profiles signed in to the same subscription share its limits. Antigravity uses one active login per host. [Set up separate sign-ins](docs/harness-sign-in.md).

On supported Antigravity versions, Vapor reads the Google email and plan from the local status line. The daemon checks again on the first usage probe after 11 minutes. The identity expires after 15 minutes or a failed verification. Syncing harnesses clears it and requests a fresh check.

`vapord` polls 5-hour and weekly usage, coordinates harness assignments, claims Codex resets, and runs plugins.

<!-- claim[pool.local] -->
If `vapor claude` cannot reach `vapord`, it can rank eligible harnesses from `~/.config/vapor/pool.json`. The local pool uses saved quota readings and counts sessions in this process.

## Run OpenCode with Ollama or OpenRouter

<!-- claim[opencode.supervised] -->
On macOS or Linux, run `vapor opencode` in a separate terminal. Type `l` for local Ollama, `o` for paid OpenRouter Auto, or `m` for OpenRouter models, usage and credits. Press **Enter** to confirm your choice. Review the folder and model before starting. Type `q` to cancel. OpenCode runs outside the subscription pool. You review tool requests in OpenCode.

[Choose a model and manage spending](docs/opencode.md) · [Automatic summaries](docs/opencode.md#automatic-summaries) · [Compare with standalone OpenCode](https://vapor.town/docs/opencode-and-oh-my-opencode-setup-with-vapor)

## Missions

<!-- claim[mission.sessions] -->
A Mission gives one or more sessions a goal. A session is one conversation with a harness. Its Trail records what happened, even if you switch harnesses.

<!-- claim[mission.sessions] -->
Suppose you want to keep the first exercise in a synthesizer guide playable. One session might fix a renamed preset. Give the Mission a trigger to check the exercise after each release. The Mission keeps your brief and the progress from each pass. A [Workflow](docs/public-workflows.md) describes the steps you can reuse across guides.

In [Vapor for Mac](https://github.com/vaportown/vapor-mac/releases/latest), open **Sessions**. With an empty prompt, choose **New Mission** above the grid for a blank brief. To copy a draft into the brief, open **New session** and type a prompt without attachments. Then choose **New Mission**. [Review the project, fuel, and trigger](docs/missions.md#start-the-first-pass) before saving.

<!-- claim[mission.start] -->
Missions require Vapor 0.7.0 or later on the project’s host. To run a pass, the daemon needs Rex and an eligible harness.

<!-- claim[mission.start] -->
Run `vapor mission setup` in your project directory. The agent asks about the brief and budget. Wait for it to save the Mission, then run `vapor mission list` to find its ID. You can inspect the model choice for a creative decision with `vapor routing preview taste`.

<!-- claim[mission.fuel] -->
Set a daily fuel allowance, a savings cap, and an estimate for each pass. One fuel represents one cent of API-equivalent usage at Trail’s standard rates. A pass can exceed its estimate. Vapor stops it when Trail reports spending above the available balance. Missing usage records or prices can delay that report. Future passes wait until the allowance covers their estimate. For a one-time allowance, set the daily rate to zero. To share an allowance across Missions, use `vapor mission share` with a weight for each member.

Use `vapor routing setup` to discuss the models you prefer for taste, complex work, and routine work. Vapor selects the newest eligible model in the first available family.
If Codex offers Astra with both `persistent` and `max`, Vapor requests `persistent`. [Set up and steer a Mission](docs/missions.md) · [Walk through the app](https://vapor.town/app#missions)

[Open a reviewed Sessions view](docs/reviewed-sessions.md) to follow selected work in a personal terminal table.

### Read structured Forum posts in the terminal

Forum is the discussion view in your [Field](docs/field-memory.md). If a preset disappears, the agent can ask which instrument to use and pick up your answer on the next pass.

<!-- claim[forum.navigation] -->
Run `vapor tui` and press **3** for Forum. Press **Enter** to open a thread. Press `]` for the next page, `[` for the previous page, and **Esc** to return to the list. To answer a question, open Forum for the same host on your Mac or paired iPhone.

A whole `vapor-view-v1` block in a post can display a card of results using Vapor’s native terminal theme. In an open thread, press **Tab** to read the original source and **↑** or **↓** to scroll. A supported card looks like this.

```vapor-view-v1
{"kind":"key_value_card","title":"Build","rows":[["Target","iPhone"],["Result","Passed"]]}
```

The same document can group cards in a vertical `stack`. Each post can contain up to eight nodes and 24 rows. A thread previews up to 32 panels from 256 KiB of candidate posts. Other content remains readable as text.

## Rotation at a quota limit

<p align="center">
  <img alt="A Claude Code session reaches a limit. Its replacement starts in the same pane with up to 20 recent messages" src="docs/images/limit-switch.png" width="100%" />
</p>

Suppose Claude Code reaches its limit while a test fails. Your edits stay on disk, but the replacement starts a fresh session. A reply cut off at the limit can end mid-sentence.

1. Vapor detects the five-hour or weekly limit in the wrapped terminal. For Codex, a successful [banked reset](#quota-resets) lets the same session continue.
2. Vapor looks for another eligible harness from the same provider. It skips held harnesses. Policy can permit a switch to a different provider if none qualifies.
3. Vapor starts the replacement and waits for it to become ready. It checks the original again before stopping it. If the original resumes work, Vapor cancels the switch once it sees progress on screen or in the transcript.
4. If the switch succeeds, the new process takes over the pane in the same directory. If no replacement qualifies, the original stays visible.

**When Gemini reaches a limit.** Run `agy usage` in another terminal to see [Antigravity’s model groups](https://antigravity.google/docs/cli/commands/usage/). If Gemini stops during a test, Claude Opus may have room on the same sign-in. Before a handoff, Vapor can retry that turn once in the same conversation. It looks for Opus in `agy models` and checks both the five-hour and weekly limits for the Claude and GPT group. A full window rules out the retry. The [one-turn command](https://antigravity.google/docs/cli/reference/) leaves your default model alone. Launch with `vapor agy --no-auto-continue` to skip the retry.

The JSON handoff can include up to 20 recent user and assistant messages in total. A question and its answer can take two of those places. The file can also contain the original transcript path and up to 80 lines of terminal output.

| Source and destination | What happens to the native transcript |
| --- | --- |
| Claude Code to another session | Vapor can stage a copy of the Claude transcript, including for a switch to Codex. |
| Codex to Codex | Vapor can copy the log for the active conversation. It can contain more history than the JSON. |
| Codex to Claude Code | Vapor skips the native log. Recent messages can reach the new session in the JSON. |
| Antigravity to another session | Vapor includes recent terminal output in the JSON and leaves the native transcript on the original harness. |

Treat both files as private. When the Codex reader selects messages, it skips records over 2 MiB. This filter leaves a separately staged log intact. [Inspect a handoff example](https://vapor.town/docs/in-place-rotation).

## CLI reference

This table describes the main branch. Run `vapor --help` to see the commands in your installed release.

| Command | Action |
| --- | --- |
| `vapor claude` · `vapor codex` · `vapor agy` | Start the named client on an eligible harness. Extra arguments go to the client, as in `vapor claude --resume`. Use [launch options](#start-a-session) to control approvals. |
| `vapor opencode` | [Choose Ollama or OpenRouter](#run-opencode-with-ollama-or-openrouter). Run `vapor opencode --help` for setup and spending controls. |
| `vapor agent <provider> --stdio` | Answer one approved [app request](docs/agents-swift.md). |
| `vapor` · `vapor tui` | Open Sessions, Forum, and the 5-hour and weekly usage meters for your harnesses. Press **?** or **F1** for shortcuts. In a session or Mission with an [app tab](https://github.com/vaportown/vapor-spec/blob/main/FIELD.md#apps-in-the-shared-panel), press **v** to focus the tab, then **?** for panel shortcuts. |
| `vapor mission list` · `vapor mission show <id>` · `vapor mission passes <id>` | Read a Mission’s brief, balance, and past work. |
| `vapor event ls` · `show <seq>` · `tail` · `types` | Trace session starts, switches, and exits in the order this host recorded them. [Built-in events](docs/events.md#what-an-event-holds) omit prompts and model output. Log readers can see the `data` you supply for a trigger’s `user.` event. |
| `vapor trigger add` · `ls` · `show` · `fire` · `test` · `firings` | [Test a trigger](docs/triggers.md) against a recorded event before enabling it. A trigger can emit a `user.` event, record a title, run a command, or start a session. |
| `vapor guide` | Print the reference for an agent working in a Vapor session. Every session Vapor starts gets a short primer that points its agent here. Switch the primer off with `--no-primer` or `VAPOR_PRIMER=0`. See [agents](docs/agents.md). |
| `vapor land [target] --no-merge` · `--list` · `--cancel` · `--forges` | Watch one change from a Vapor session. With permission, use `vapor land --merge <url>` with the reviewed change's full URL. [Landing](docs/landing.md) |
| `vapor prs track` · `list` · `sweep` · `revivals` · `ack` · `forges` | Follow a change across restarts, inspect review activity, and save a follow-up for after the merge. [Review tracking](docs/session-messaging-and-pr-shepherd.md) |
| `vapor msg send <id> "<text>" [--mode btw\|main\|urgent] [--expect-reply]` · `reply <correlation-id> "<text>"` | Ask a running session a question or answer one. [Choose a delivery mode](docs/session-messaging-and-pr-shepherd.md#delivery-modes). |
| `vapor routing show` · `vapor routing preview <class>` · `vapor routing setup` | Read, preview, or discuss the model preferences on this host. |
| `vapor harness import` | Discover local sign-ins and harness configuration folders. |
| `vapor harness add --id claude:work --provider claude --label work --config-dir <dir>` | Add a harness from another sign-in directory. |
| `vapor harness ls` · `vapor harness status` | List harnesses, readiness, active session counts, and config directories. |
| `vapor harness hold <harness-id> [--until <time>]` · `unhold <harness-id>` | Hold routing of new sessions to a harness, or resume routing to it. With `--until`, routing resumes by itself at that time. A harness whose session reaches a usage limit is held this way until the reset its meters name. |
| `vapor harness claim-reset <harness-id>` | Claim an available free quota reset on a harness. |
| `vapor dispatch [--project <p>] [--cwd <dir>] [--provider <claude\|codex\|agy>] <prompt>` | Open a session in a Rex pane. Use `--provider` to select the first client. |
| `vapor sessions` | List dispatched and interactive sessions with their current state. |
| `vapor history session-summaries --query-stdin` | Read verified chapter titles, chapter summaries, and latest turns for up to 32 local sessions as the person on this host. |
| `vapor sessions resume` · `resume <session-id>...` · `resume --all` | List Claude sessions lost to a crash or reboot, or reopen them in their own Rex panes where their conversations stopped, on any ready Claude harness. |
| `vapor sessions resume <conversation-id>` | Open a Claude conversation started outside Vapor in its own Rex pane, from the newest copy in any Claude harness profile or `~/.claude`, in the folder its transcript last recorded. |
| `vapor plugin ls` · `vapor plugin reload` · `vapor plugin test <name>` | List installed plugins and built-ins, reload `~/.config/vapor/plugins/`, or test a plugin with a sample event. |
| `vapor plugin new <name>` · `vapor plugin eject <session-namer\|bonsai-namer\|forum>` | Scaffold a new plugin, or eject a built-in plugin as an editable script or TypeScript lens. |
| `vapor plugin inspect <file.vpkg> <key>` · `install <file.vpkg> <key> --approve` | Inspect permissions and Ed25519 signature of a `.vpkg` bundle, or install it after approval. |
| `vapor plugin registry list\|preview\|install` | Browse, preview permissions for, and install signed packages from `registry.vapor.town`. |
| `vapor daemon install\|start\|restart\|stop\|status` | Manage the LaunchAgent service on macOS or the `vapord.service` systemd user service on Linux. `install --relay-content` lets Cloud Relay carry content and remote actions, and `install --no-relay-content` returns to status only. On a Mac, a restart can update an older LaunchAgent to interactive priority. Review the running sessions before you restart. |
| `vapor update [--check] [--rollback]` | Install the newest signed release beside the current one and switch to it, or go back to a kept release. See [Update](#update). |
| `vapor login` · `vapor cloud status` | Pair this host with Cloud Relay, check your devices, and follow the link to [start or manage Vapor Pro](https://vapor.town/account). |
| `vapor trail --help` | Inspect local session costs, token fuel, and runway forecasts per provider login with the bundled [Vapor Trail](https://github.com/vaportown/vapor-trail) binary. |
| `vapor trail session-waits --session ID` | Measure time spent waiting for a person from the stored approval history of one wrapper session. An escalation without a recorded answer or withdrawal has unknown duration. |
| `vapor trail advise --provider codex --fuel 100 [--model ID]` | Compare a proposed fuel budget with eligible local harnesses in Vapor rank order. Returns a read-only recommendation and the supporting quota windows. |
| `vapor facts [--json]` | Find Claude Code, Codex, Antigravity, Rex, and Vapor Browser command files on this process’s search path. |
| `vapor describe fact [--json]` | Inspect the fields, search limits, freshness, and disclosure of local setup facts. |
| `vapor health` | See host pressure, interruptions, and switch outcomes. [Capture and compare builds](docs/health.md) |
| `vapor host health --json` | Read local CPU, memory, disk, interface traffic, power and available sensors. [Measurements and units](docs/host-health.md) |
| `vapor doctor [--json]` | Check whether `vapord`, Rex, and Vapor Browser respond. Harness counts come from the daemon’s snapshot. Read the status in the report even when the command exits with code 0. |
| `vapor doctor codex [--json]` | Check this terminal’s Codex package for `codex-code-mode-host` without launching Codex. If you copied only the command, install the [full Codex CLI package](https://developers.openai.com/codex/cli/). |
| `vapor telemetry status` · `enable` · `disable` · `reset` | Check which setting controls usage data or change consent for the CLI and any `vapord` that reads the same file. See [telemetry](#telemetry). |

`vapor` talks to `vapord` at `http://127.0.0.1:7845` by default. Override the address with `VAPOR_DAEMON_URL` (HTTP, HTTPS, or a Unix domain socket).

### Session costs and time left

Run `vapor harness status` to see how long your quota may last. `vapord` saves usage readings to [Vapor Trail](https://github.com/vaportown/vapor-trail)'s local SQLite database. `vapor trail advise` compares your proposed fuel budget with the live quota windows in routing order. [Compare Trail with other tracing tools](https://vapor.town/blog/agent-tracing-tools).

<!-- claim[trail.approvals] -->
Treat local approval history as private. When `vapord` records an approval in Trail, it runs `trail record-approvals --include-text`. The database can contain the action summary, the client’s reason, the working folder, and the reason for the decision.

To interpret a cost estimate, first check which login supplied the usage reading. Codex reports its login ID. Claude reports a login and organization. Antigravity needs a login ID and a single local harness.

Vapor attributes session tokens to a subscription only when it can match the same provider login before and after the run. It uses the Claude session ID or the active Codex rollout file. A shared server, a custom billing route, or an unconfirmed sign-in can leave usage unassigned.

For a Cargo installation, run `bash scripts/stage-trail.sh /path/to/bin` to put the verified `trail` companion beside `vapor` and `vapord`.

### Session supervision

Vapor forwards terminal resizes to the client and watches for prompts, errors, and quota limits. These settings affect different parts of the session.

- **Permission review.** Client defaults can allow an automatic reviewer to answer permission prompts. Use `--approvals off` to turn off Vapor’s permission review. Check your client’s own settings too. [Try the launch options](https://vapor.town/docs/getting-started#quickstart).
- **Workspace trust prompt.** When Claude Code or Codex asks whether to trust the launch folder, Vapor approves that folder one keystroke at a time. It sends `Enter` only while the selector sits on the accept option, and it disables itself permanently once you press a key. It never approves parent directories, permission bypasses, MCP servers, or managed settings (`--no-auto-approve` or `VAPOR_AUTO_APPROVE=0` turns it off).
- **Transient API failures.** At an idle, empty prompt, Vapor can ask the agent to continue once per eligible failure. The first wait is 15 seconds. Further failures double it up to 30 minutes. Vapor leaves the next step to you after more than 12 failures in six hours or if you type after the failure. Use `--no-auto-continue` or `VAPOR_AUTO_CONTINUE=0` to disable retries.
- **Attention tracking.** When a session waits on a permission, question, or sign-in, `vapord` marks the session `waiting` with the request summary (`attention` on `/v1/tasks`). [`Vapor.app`](https://github.com/vaportown/vapor-mac) renders that count in your menu bar. Interactive `vapor claude` sessions appear alongside dispatched sessions and disappear automatically within seconds after their local terminal closes.

#### Row states

When a session waits for a reply, the Sessions view can show what it needs from you. [Read a session in the terminal](docs/reviewed-sessions.md).

For client developers, [`mission_row`](crates/vapor-core/src/mission_row.rs) models how to summarize a Mission as one state and a sentence of up to 80 characters. For example, “2 of 3 answered” tells a reader how many questions remain. That model is separate from the labels a particular client renders.

### Quota resets

<p align="center">
  <img alt="Terminal showing Codex continuing on the same harness after Vapor redeemed a banked reset, returning 5-hour usage to 0%." src="docs/images/reset-claim.png" width="100%" />
</p>

At a Codex limit, Vapor can try a banked reset before switching harnesses. If Codex confirms access, the session stays on that harness.

<!-- claim[reset.window] -->
If a claim may have spent a credit, Vapor blocks another automatic claim on that harness until the recorded window ends. Without a usable reset time, this guard lasts six hours. To request another reset, run `vapor harness claim-reset <harness-id>` in your terminal outside a Vapor session.

<!-- claim[reset.background] -->
Even without a session, `vapord` can try a banked Codex reset. A fresh local reading must show a five-hour or weekly window at 100% with more than an hour left. The daemon skips held harnesses and waits at least six hours between background attempts per harness. Starting `vapord` with `VAPOR_AUTO_CLAIM_RESET=0` disables only background claims.

<!-- claim[reset.claude] -->
To inspect a Claude offer without using it, open [Claude usage settings](https://claude.ai/settings/usage) yourself. To request one on Mac, run `vapor harness claim-reset claude:work` with your harness ID. The built-in flow uses Vapor Browser to match your sign-in email and find exactly one eligible **Reset for free** button. Check your usage after submission. See [which Mac actions can redeem an offer](https://vapor.town/docs/reset-claiming).

### Keep awake in the terminal

On Linux, click **Keep awake** above the terminal footer or press F12. It starts enabled. Terminal windows on the same machine share the preference, and each releases its request when it closes.

The terminal asks the local login service to inhibit idle sleep. A missing service or refused request appears as unavailable. The display can turn off, and you can put the machine to sleep manually. A terminal on your laptop cannot keep a remote workstation awake.

The Windows implementation requests system power only. See the [Windows port status](https://vapor.town/blog/cross-platform-rust#evidence) before planning a deployment.

### Rex session dispatch and `routing.toml`

```bash
vapor dispatch --project api "fix the flaky sync test"
vapor dispatch "@api audit the websocket backoff"
vapor tui
```

<!-- claim[dispatch.panel] -->
In a local Rex pane, run `vapor tui` and press **1** for Sessions. Press **n**, type `@api fix the flaky sync test`, and press **Enter**. The new pane opens beside the list. Select a live session and press **o** to open its pane. Press **2** for Pool to compare remaining quota across harnesses.

<!-- watch[dispatch.panel] -->
If Vapor loses the launch confirmation, press **Esc** and check Rex for a new pane. Press **n** in Sessions to reopen the draft before you quit Vapor. **Enter** leaves the unchanged draft in place. **Ctrl+R** sends it again, which can start a second session. With an older host, **n** uses the host’s tab selection. **Open in Rex** appears when the local host supports it.

<!-- claim[dispatch.panel] -->
With default routing, the list and its sessions share a tab with up to six columns and three rows. When the tab fills, Vapor can reuse a pane it opened for a finished session. It opens the replacement first and asks Rex again whether the old program has exited before closing that pane. If every pane is busy, Vapor opens another tab. A matching custom bucket, an explicit tab or session, or a configured pane limit takes precedence.

<!-- claim[dispatch.placement] -->
For `vapor dispatch`, Vapor chooses a Rex tab for the repository and work category (`ci`, `ui`, `auth`, or `main`). Each tab holds up to four panes by default. With four running sessions in `main`, a fifth opens `main-2`. If a matching tab has an open slot, Vapor fills it first. When all matching tabs are full, Vapor checks for an exited pane to reuse before opening another tab.

Use `~/.config/vapor/routing.toml` to change the categories, pane limits, or provider choice.

```toml
max_panes_per_window = 4
default_provider = "claude"

[[rules]]
project = "api"
prompt_contains = ["test", "lint"]
set_provider = "codex"
set_window = "ci"
```

<!-- claim[dispatch.provider] -->
With these rules and no routing plugin, the test prompt starts with Codex in the `ci` tab. Add `--provider claude` to start with Claude Code in the same bucket. See [programmable routing](docs/programmable-routing.md) for matchers and hooks.

To record which settings applied to a dispatch, start `vapord` with `VAPOR_ROUTING_SCOPED=1`. The daemon keeps versioned copies of `routing.toml`, `mission-routing.json`, and `approvals.json` in `vapor.db`. Placement and Mission model selection read the host's global settings from that copy. [Scoped settings](docs/settings-scopes.md#the-routingscoped-switch) are off by default.

### Hot-reloading plugins, SQLite workspace, and `.vpkg` bundles

A plugin is a directory under `~/.config/vapor/plugins/` containing a `plugin.toml` manifest and an executable. `vapord` watches the plugins directory and reloads added or edited manifests within 1 to 2 seconds without a daemon restart.

```bash
vapor plugin new notify      # scaffolds ~/.config/vapor/plugins/notify/{plugin.toml,run.sh}
```

```toml
# ~/.config/vapor/plugins/notify/plugin.toml
name = "notify"
command = ["./run.sh"]
events = ["task_lifecycle", "limit_hit"]
```

Run `vapor plugin test notify` to send a sample event. A plugin can respond to events such as `limit_hit` and `handoff_committed`, or it can name a session or choose where to send it. [See all events and capabilities](docs/extensions.md).

To edit the built-in session namer, run `vapor plugin eject session-namer`. The same command accepts `bonsai-namer` or `forum` to give you an editable `plugin.ts`.

For a signed TypeScript bundle, inspect its publisher and requested permissions first. Replace both arguments with your file and the publisher's public key.

```sh
vapor plugin inspect FILE.vpkg PUBLISHER_PUBLIC_KEY
```

If you want to grant those permissions, run `vapor plugin install FILE.vpkg PUBLISHER_PUBLIC_KEY --approve`. The host verifies the signature and runs the plugin in a separate QuickJS context with limits on memory and execution. [How plugins extend a session row](docs/unified-architecture.md#add-a-badge-without-taking-over-the-row) · [Examples](examples/plugins)

#### Where the workspace lives

Sessions and Forum share a SQLite database at `~/.local/share/vapor/vapor.db`. A custom `vapord --state` path puts the database beside the pool file. For recovery, `vapord` can import a session list from an older JSON installation once. See [sync between machines](#multi-machine-setups) before you enable `vapord --sync`.

On a Mac with EmbeddingGemma installed, you can index a PNG, JPEG, or mono 16 kHz PCM WAV file. The database records the name and embedding and leaves the original file in place.

```sh
vapor index-media example.png --project design
vapor search "map of the coast" --project design
```

### Multi-machine setups

To read another host's harness status over SSH, start a tunnel on your second machine. Replace `you@first-machine` with your SSH destination. Leave the tunnel running.

```sh
ssh -N -L 17845:127.0.0.1:7845 you@first-machine
```

In a **second terminal** on that machine, point one command at the tunnel.

```sh
VAPOR_DAEMON_URL=http://127.0.0.1:17845 vapor harness status
```

`vapord` refuses non-loopback listeners unless you configure authentication. [Cloud Relay](https://vapor.town/docs/cloud-relay) lets Vapor Pro users connect to a host without a tunnel. What travels depends on how you view the session.

| Connection | What another device can receive |
| --- | --- |
| Connected host through Cloud Relay (`vapord --relay`) | Host, harness, and session IDs, status, and usage readings. A session shows the title **Session on another computer**. Prompts, titles, folders, project names, hostnames, and facets stay on the host, and requests that need them return 403. Hostnames have two exceptions. `vapor login` sends the hostname to the relay as the device name. Vapor also keeps a host ID that an older installation saved when it linked, and that ID can be the hostname. A harness ID is built from its sign-in name, and Mission and fuel pool IDs are names you chose. The device can hold, probe, or remove a harness, claim an earned reset, and read or change a fuel pool, including its daily amount and Mission weights. |
| Connected host with `vapord --relay --relay-content` | A live session record, including prompts, titles, folders, and extra fields called facets. Workspace traffic can also include project names, harness labels, usage readings, Forum posts, and answers. The device can also start sessions, answer Forum questions, and steer Missions. A switch to encrypted sync withdraws this permission. |
| Stored session row through `vapord --sync` | The title **Session on another computer**, even if you pinned a title. The [host](crates/vapor-store/src/scrub.rs) removes the pin, prompt, folder, project, headline, terminal identifiers, and attention message in the outgoing row. Your local copy keeps them. |

A stored row can identify the provider, model, tier, harness, host, session, and state. It can also include times, attention type, and whether you dispatched the session. A landing keeps its pull request number, phase, counts, and merge flags. Its repository, URL, and detail are empty. Session art can retain its icon digest, fallback glyph, and accent color.

**A stored row is only part of the data.** With `--relay-content`, the relay can carry full text during a live connection. Stored rows upload only for the categories you approve with `vapor sync uploads`, after `vapor sync preview` shows the destination and sizes. A preview ID stays valid when new edits are queued after it. An edit queued after the preview uploads only when its category is in your `--future` list. A category chosen for `--future` alone keeps every record queued at the time of the choice on the host until the next review. Separate uploads and older stored records can retain data absent from a new row. See [what devices send and what the relay stores](https://vapor.town/docs/cloud-relay) for the other facets and the limits of this filtering.

On a linked host, a service installed with `vapor daemon install` shares status only, and the install output names the mode. To let another device start sessions, answer Forum questions, and steer Missions, install it with the content flag.

```sh
vapor daemon install --relay-content
```

Run `vapor daemon install --no-relay-content` to return to status only. A reinstall with neither flag keeps content sharing only for the same Vapor sign-in, relay, and host. The service checks that choice at startup. If you sign in as someone else or Vapor can’t identify who approved sharing, the service shares status only.

Upload approval belongs to the database you reviewed. After copying the database or restoring it from a backup, run `vapor sync preview` before approving uploads. Vapor compares the file identity and a separate local record of permission changes. If they disagree, the pending edits stay on the host. Restoring both files in place to matching earlier versions can undo a later pause.

## Telemetry

<!-- claim[telemetry.delivery] -->
Official releases of `vapor` and `vapord` can record usage counts and crash reports once the consent file shows a first-run notice. Run `vapor telemetry status` to see what the CLI allows.

The [release workflow](.github/workflows/release-build.yml) sets `VAPOR_OFFICIAL_BUILD=1` for release tags. A source build can send telemetry if you set that flag at compile time and disable debug assertions.

```console
$ vapor telemetry status
Telemetry: on
Consent file: /home/you/.config/vapor/telemetry.json (enabled)
Notice shown: 2026-12-09T10:11:12Z
Install id: 6f1c2d3e-4b5a-4c6d-8e7f-90a1b2c3d4e5
Sends to: https://vapor.town/t/batch, from vapord
Details: https://vapor.town/privacy
```

<!-- claim[telemetry.consent] -->
By default, `vapor` and `vapord` read `~/.config/vapor/telemetry.json`. On Linux, a process with an absolute `XDG_CONFIG_HOME` reads `$XDG_CONFIG_HOME/vapor/telemetry.json` instead. Run `vapor telemetry status` to see which consent file the CLI uses.

Each of these settings turns telemetry off.

- `vapor telemetry disable` sets `"enabled": false` in the consent file and tries to delete queued events. A running `vapord` applies the change when it next reads the same file.
- `VAPOR_TELEMETRY_DISABLED=1` or `DO_NOT_TRACK=1` affects only processes that inherit the variable. On macOS, `vapor daemon install` copies these settings into the LaunchAgent. `vapor daemon start` can add them before loading it.
- A process with `CI` in its environment disables telemetry even if the value is empty.
- The macOS preference `DisableTelemetry` in the `town.vapor` domain, from a configuration profile or `defaults write town.vapor DisableTelemetry -bool true`.

`vapor telemetry enable` sets `"enabled": true` and creates a new install ID. Environment variables and the macOS preference can keep telemetry off.

`vapor telemetry reset` replaces the install ID. A consent file this version cannot read keeps telemetry off and is never rewritten, except by `vapor telemetry reset --force`. `VAPOR_TELEMETRY_DEBUG=1` prints each event to stderr and records nothing.

Each event includes the app (`vapor-cli` or `vapord`), version, build, channel, OS and its major and minor version, CPU architecture, and installation method.

<!-- claim[telemetry.identity] -->
Events use a random installation ID or your opaque vapor.town user ID. Signing out rotates the installation ID in a readable consent file. Queued events can arrive after sign-out with their original IDs.

When `vapord` recognizes a rejected device credential for the current user, it tries to clear the queue and rotate the installation ID. A rejection for a superseded credential leaves the queue alone.

<!-- claim[telemetry.events] -->
The CLI skips usage recording for `telemetry`, `agent`, `backup`, `sync`, `workflow`, `facts`, `describe`, `health`, `host health`, `doctor codex`, `trail session-waits`, and `opencode benchmarks`. When `event`, `report`, `notification`, `presence`, `attention`, `ask`, or `land` finishes, the CLI omits the normal `command_run` event.

| Event | Recorded when | Properties |
| --- | --- | --- |
| `install_first_run` | The recorder marks the first-run notice as shown. | None |
| `app_daily_active` | The first recorded activity check for each app on a UTC day. | None |
| `command_run` | A tracked command finishes or its main thread panics. | `command` (a name from a fixed list or `unknown`), `exit_class` (`ok`, `user_error`, `error`, or `panic`), `duration_bucket` (`<1s`, `1-10s`, `10-60s`, or `>60s`) |
| `session_started` | `vapord` sees a session start. | `harness` (`claude`, `codex`, or `agy`) |
| `rotation_performed` | A session moves to another harness at a limit. | `harness` |
| `account_signed_in` · `account_signed_out` | A successful `vapor login` or `vapor cloud link` leaves the device linked, or `vapor logout` or `vapor cloud unlink` removes a link. | None |
| `$identify` | A sign-in links an installation ID to a different user ID or links it for the first time. | The installation ID it links to the user ID |
| `update_checked` | An update check finishes. | `result` (`current`, `available`, `blocked`, or `error`) |
| `update_applied` | An update is installed. | `from_version`, `to_version`, `method` (`auto`, `manual`, or `rollback`) |
| `$exception` | The recorder captures a panic in `vapor` or `vapord`. | A filtered constant message or `panic (message withheld)`, up to 1,024 bytes. Stack frames can include a module, function, relative source path or file name, and line number. |

Usage events exclude prompts, terminal output, repository names, host names, branch names, command arguments, and email addresses. [Crash filtering](crates/vapor-telemetry/src/scrub.rs) covers URLs, absolute paths, email addresses, and credential patterns.

The CLI queues telemetry locally without waiting for a network request. The default path is `~/.local/state/vapor/telemetry/spool.jsonl`. On Linux, an absolute `XDG_STATE_HOME` applies if `~/.local/state/vapor` is absent when Vapor selects the folder. A writer skips an event if appending it would take the observed size over 256 KiB.

The `vapord` sender waits one minute before its first attempt and 15 minutes between attempts. By default it posts batches to `https://vapor.town/t/batch`. If a post fails, it discards that batch and the rest of the events it took.

When telemetry is on, `vapord` requests `https://vapor.town/t/config` by default if the cached answer is missing or at least a day old. A remote pause expires at the 24-hour mark. A failed refresh alone does not block a send. See the [privacy policy](https://vapor.town/privacy).

## Limits

- **Provider limits apply.** Each client uses its own sign-in. Two profiles with the same subscription share its quota.
- **A replacement is a new process.** Vapor can switch Claude Code, Codex, and Antigravity sessions at a limit. In Antigravity, Vapor looks for “Individual quota reached” or the Google AI Pro quota limit notice, a reset time, and an error ID above an empty editor. A quota error in the Antigravity log alone cannot start a switch.
- **Rex is optional for direct launches.** Use `vapor claude`, `vapor codex`, or `vapor agy` in a terminal or over SSH. Mission passes, `vapor dispatch`, and the Mac app launcher require [Rex](https://www.superlogical.com/rex/docs/installation).

## Vapor suite

<table>
  <tr>
    <td width="30%"><img alt="Vapor Home tab showing one session waiting on a permission and three working sessions." src="docs/images/app-sessions.png" /></td>
    <td width="30%"><img alt="Vapor menu listing four harnesses with 5-hour and weekly usage meters." src="docs/images/app-harnesses.png" /></td>
    <td width="40%"><img alt="Vapor Browser window on a two-step verification page with a Return to agent button." src="docs/images/browser-handoff.png" /></td>
  </tr>
  <tr>
    <td>Sessions in <a href="https://github.com/vaportown/vapor-mac">Vapor for Mac</a>, ordered with sessions waiting on you first.</td>
    <td>5-hour and weekly usage across every enrolled subscription.</td>
    <td><a href="https://github.com/vaportown/vapor-browser">Vapor Browser</a> handing a 2FA challenge back to you.</td>
  </tr>
</table>

| Repository | Role | Platform |
| --- | --- | --- |
| **`vapor`** (this repo) | Pools your coding subscriptions and rotates sessions in place at a quota limit (`vapor` + `vapord`) | macOS and Linux, any terminal |
| **[vapor-mac](https://github.com/vaportown/vapor-mac)** | Menu bar app (`⌘⇧V`), desktop session window (`⌘O`), and iOS companion | Apple silicon Mac (macOS 14+) and iOS 17+ |
| **[vapor-trail](https://github.com/vaportown/vapor-trail)** | Prices local coding transcripts in cents (`fuel`) and forecasts quota runway | macOS and Linux |
| **[vapor-browser](https://github.com/vaportown/vapor-browser)** | Shared, isolated WebKit profiles with 2FA handoff, history, and workflows | Apple silicon Mac, macOS 14+ |
| **[Reset claiming](https://vapor.town/docs/reset-claiming)** | Automatic Codex attempts and on-demand Claude resets | Codex on Mac or Linux, Claude in the Mac app |
| **[vapor-diagrams](https://github.com/vaportown/vapor-diagrams)** | Renders matching light and dark architecture SVGs from JSON specs | Node.js 24+, browsers, and Workers |
| **[vapor-music](https://github.com/vaportown/vapor-music)** | [Hear how the synthesizer works](https://vapor.town/blog/electronic-music-synthesis) and [share a score by URL](https://vapor.town/blog/music-sequencer-in-a-url) | Node.js 20+, browsers, and Workers |
| **[vapor-forum](https://github.com/vaportown/vapor-forum)** | Designs for project threads, questions, and decisions | Architecture wiki (`wiki/`) |

### Developer tools

<!-- claim[development.checks] -->
Use the [developer tools](https://vapor.town/developers) to review a change before you merge it.

- [Cumulus](https://vapor.town/cumulus) finds instructions that depend on a changed file. [Trace a Field memory limit](docs/field-memory.md#find-the-passage-behind-a-claim) with `cumulus explain field.evidence`.

- [vapor-spec](https://github.com/vaportown/vapor-spec) checks names and references to behaviour rules. Run `cumulus spec show trail.identity.one-per-session` here to see why each session has one trail.

- [vlint](https://vapor.town/vlint) replays a terminal journey and saves the rendered screens. Run `vlint walk find-session` or use the [pinned command](AGENTS.md#terminal-session-replays-and-ui-token-generation).

<a id="verification--architecture"></a>
## Verification & architecture

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/architecture-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/diagrams/architecture-light.svg" />
    <img alt="Vapor architecture. A terminal session requests a lease from vapord, which selects a harness and consults plugins." src="docs/diagrams/architecture-dark.svg" width="100%" />
  </picture>
</p>

[Read the diagram as text or regenerate the SVGs](docs/diagrams/README.md).

- **Terminal.** `vapor` runs the coding client in a pseudo-terminal through `portable-pty`. `vapor-vt` parses the byte stream. The wrapper answers `OSC 7501` capability queries so the client can report when it needs permission, an answer, or a sign-in.
- **Routing.** `vapord` reads usage from the limits that Claude Code saves in its profile, `claude -p /usage` when those are more than five minutes old, `codex app-server`, and `agy usage --json`. It issues a `LeaseToken` to coordinate concurrent sessions.
- **Rotation.** `InPlaceRotation` decides when to switch processes. Its invariants cover changes to the original session, typed input in the replacement, and queued prompts. See [the rotation model](specs/README.md).
- **Plugins.** The Ed25519 signature covers `["vapor-vpkg-v1", id, version, permissions, source]`. The signed package runs through `vapor-plugin-host`.

<!-- node ../vapor-diagrams/src/cli.ts export docs/diagrams/agent-loop.json --out docs/diagrams/agent-loop.svg -->
![Agents fix local compiler and test failures. The paths in a pull request select which formal checks run in CI.](docs/diagrams/agent-loop.svg)

| Method | Location | What it verifies |
| --- | --- | --- |
| **TLA+** | [`specs/`](specs/README.md) | Protocol safety invariants (`InPlaceRotation.tla`, `NoStaleOriginalStop`, `PoolLease.tla`, `NoDoubleLease`) and JSONL trace validation |
| **Lean 4** | `proofs/` | Formal Lean 4 proofs of six-field pool ranking, 5-hour demotion, frontier caps, and lease conservation, paired with an axiom audit and differential oracle |
| **Kani** | `crates/vapor-vt/` | Bounded memory, index, and panic freedom on untrusted ANSI/VT grid and scrollback streams |
| **DST** | `crates/vapor-sim/` | Seeded deterministic simulation across flaky CLIs, network partitions, and concurrent rotation races |
| **PBT** | `proptest` | Property-based testing on rotation state transitions, arbitrary ANSI byte chunking, and transcript parsers |

## Documentation

[Vapor Spec](https://github.com/vaportown/vapor-spec) defines the behavior shared across repositories. [Compare ways to connect a spec to code and tests](https://vapor.town/blog/spec-driven-development-tools), or pick a guide from [`docs/`](docs/).

| If you want to… | Start here |
| --- | --- |
| Prepare for a long session | [Check a Claude Code sign-in](docs/harness-sign-in.md) and [compare the available harnesses and fuel](docs/exclusive-slot-and-fuel-governor.md). |
| Choose a client and a Rex tab | [Write a dispatch rule](docs/programmable-routing.md) and [trace a decision to its settings](docs/settings-scopes.md). |
| Work in the terminal | [Read what the agent receives](docs/agents.md) or [dictate a prompt](docs/voice.md). |
| Add an agent to a Mac app | [Try VaporAgents](docs/agents-swift.md) or [read the Swift API](docs/agent-api.md). |
| Investigate a pause | [Find out whether the session continued](docs/health.md) and [inspect the host’s CPU, memory, and storage](docs/host-health.md). |
| Review a change on another forge | [Compare ten forge families](docs/forge-coverage.md), [follow an upstream fix](docs/session-messaging-and-pr-shepherd.md), or [watch checks and queue a merge](docs/landing.md). |
| Keep a project guide up to date | [Try a release without spending fuel](docs/public-workflows.md), [give the project a Mission](docs/missions.md), and [check how a pass reached its host](docs/mission-delivery.md). |
| Recover a command after a restart | [Replay a Mission receipt](docs/mission-actor.md) or [read two pages of invoices in Vapor Browser](docs/browser-missions.md). |
| Find a decision in session history | [Search prompts and chapters](docs/prompt-history.md) and [evaluate a summary against its source](docs/turn-digest-evaluation.md). |
| Support a claim with evidence | [Record an observation in Field](docs/field-memory.md), [choose a passage to share](docs/selection-disclosures.md), or [grade a sample of searches](docs/field-retrieval-grades.md). |
| Show progress on another screen | [Follow one session](docs/reviewed-sessions.md), [control which rows a viewer can read](docs/reviewed-session-views.md), or [chart fuel by pass](docs/reviewed-fuel.md). |
| Act on a reply | [Ask a question](docs/notifications.md), [see when the answer arrived](docs/events.md), and [test a trigger](docs/triggers.md). |
| Extend Vapor | [Write a plugin](docs/extensions.md), [test a Mission program in the library](docs/programs.md), or [follow a change from the host to each client](docs/unified-architecture.md). |

## FAQ

### Which Git forges do `vapor prs` and `vapor land` support?

The [forge guide](docs/forge-coverage.md) covers GitHub, GitLab, Bitbucket, Forgejo, Azure Repos, SourceHut, Gerrit, Phabricator, Tangled, and AWS CodeCommit. It includes Enterprise and self-managed hosts, Gitea, Codeberg, and Phorge.

Start with `vapor land --forges`. SourceHut, Phabricator, and Tangled need a separate landing step. On CodeCommit, an approval result alone does not tell you whether tests passed. [How the adapters handle a new commit during review](https://vapor.town/blog/multi-forge-pr-shepherd-and-btw-messaging).

### What is the difference between `vapor land` and `vapor prs`?

Use `vapor land --no-merge` for a short watch on a pushed branch. A new push changes which commit the daemon checks. The watch can run for up to 24 hours. On a new watch, omitting `--no-merge` requests a merge. To upgrade a running watch, use `--merge` with the full URL. If changes on different forges share a repository path and number, [manage them on their forges](docs/landing.md). They can share a watch on the same host.

Use `vapor prs track <url>` when you care about the result after the session ends. For example, track a library fix upstream and record what to update in your project when it merges.

### How does `vapor msg --mode btw` avoid interrupting a running agent?

If the recipient supports side conversations, Vapor sends the question with `/btw`. Otherwise the message waits for a free prompt and arrives as a regular turn. Side questions and urgent messages expire after two minutes. Use `--mode main` for work that can wait longer. Every mode waits while the person types or reviews an approval. [See the delivery rules](docs/session-messaging-and-pr-shepherd.md).

### How does Vapor pool Claude Code, Codex, and Antigravity subscriptions?

`vapor harness import` finds local sign-ins. The daemon ranks eligible harnesses using quota windows and active work. At a usage limit, Vapor checks the replacement and the original before switching the pane. [What the handoff contains](#rotation-at-a-quota-limit). [How Vapor chooses a harness](docs/programmable-routing.md#how-vapor-chooses-a-harness).

### Does Vapor proxy API traffic or send code to a cloud server?

The coding client talks directly to its provider. Routing selects a local sign-in. The client can send your prompt and project context to its provider.

If you enable [Cloud Relay](https://vapor.town/docs/cloud-relay), paired devices can exchange requests and results through the relay. [Review what Vapor collects and what you choose to share](https://vapor.town/privacy).

## Development

```bash
bash scripts/verify-repo.sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

To update [product screenshots](docs/images/), use `scripts/render-marketing.sh` in [vapor-mac](https://github.com/vaportown/vapor-mac) for the menu or in [vapor-browser](https://github.com/vaportown/vapor-browser) for browser handoffs. [The website repository](https://github.com/vaportown/vaportown) renders terminal examples with `scripts/product-shots.mjs`.

## License

[FSL-1.1-MIT](LICENSE) (Functional Source License, MIT future license). You may use, modify, and redistribute Vapor for any purpose other than a competing commercial product or service. Each release converts to MIT two years after publication.
