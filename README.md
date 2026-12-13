<p align="center">
  <a href="https://vapor.town">
    <img alt="Vapor" src="https://vapor.town/studio-icons/vapor.svg" width="80" height="80" />
  </a>
</p>

<h1 align="center">Vapor</h1>

<p align="center">
  Run Claude Code, Codex, and Antigravity across your subscriptions on macOS or Linux. Vapor keeps the sessions it dispatches, your Missions, and your Forum threads for you and your agents.
  <br /><br />
  <a href="#install">Install</a>
  ·
  <a href="#quickstart">Quickstart</a>
  ·
  <a href="#missions">Missions</a>
  ·
  <a href="#how-vapor-routes-sessions">How it works</a>
  ·
  <a href="#cli-reference">CLI</a>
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

- **Pools your local subscriptions.** Run `vapor claude`, `vapor codex`, or `vapor agy` in any terminal. `vapord` weighs remaining quota, time until reset, and active sessions when choosing a harness.
- **Rotates in the same pane.** When Claude Code or Codex hits a limit, Vapor checks that a replacement is ready before it stops the original session. The handoff can carry up to 20 recent public turns.
- **Dispatches into Rex tabs.** By default, `vapor dispatch` fits four panes in a 2×2 grid in [Rex](https://www.superlogical.com/rex). Vapor looks for room in a matching tab before it tries to reuse a finished pane.
- **Supervises running sessions.** Vapor can approve the launch folder, retry a turn after a transient API error, and show which sessions need your attention.
- **Shepherds pull requests across 10 Git forge families.** `vapor land` watches CI and can queue a squash merge on GitHub. `vapor prs` tracks reviewer activity, conflicts, and follow-ups across restarts. See the [forge matrix](docs/forge-coverage.md) for merge and recall support on each host.
- **Messages live sessions without interrupting active work.** `vapor msg send <session-id> "<question>" --mode btw --expect-reply` delivers side-chat questions with `/btw` while the recipient keeps running its main turn.

Free on one machine under [FSL-1.1-MIT](LICENSE). [Vapor Pro](https://vapor.town/pricing) ($10/month) links multiple Macs and Linux hosts over Cloud Relay.

## Install

**Mac menu bar app + CLI** (Apple silicon, macOS 14 or later):

```bash
curl -fsSL https://raw.githubusercontent.com/vaportown/vapor-mac/main/scripts/install.sh | sh -s -- --with-vapor
```

**CLI only** (Apple silicon macOS, Linux x86_64, and Linux ARM64):

```bash
curl -fsSL https://raw.githubusercontent.com/vaportown/vapor/main/scripts/install.sh | sh
```

On x86-64 Linux, the GNU archive needs glibc 2.39 or later and the system SQLite library. The installer selects the static build for older glibc, musl, missing SQLite, or an unidentified C library. On Linux ARM64, it selects the static build. Set `VAPOR_TARGET` to choose a build for your system. [Compare Linux archives and older releases](docs/mission-delivery.md#choosing-a-linux-archive) · [Download the latest CLI release](https://github.com/vaportown/vapor/releases/latest)

The installer places `vapor`, `vapord`, and `vapor-plugin-host` in `~/.local/bin` (override with `VAPOR_INSTALL_DIR`). Each release goes in its own folder under `~/.local/share/vapor/versions`, `current` names the one in use, and the commands in the install folder are links through `current`, so an upgrade switches every program at once. When the install folder is outside your home folder, or the installer runs as root, the commands stay plain files instead. The installer writes a receipt to `~/.config/vapor/install.json`. Each release also publishes `vapor-release.json`, an Ed25519-signed list of its archives with their digests and sizes, and GitHub build provenance attestations for the archives (`gh attestation verify <archive> --repo vaportown/vapor`). The signing key lives in the `release` environment, whose deployments should be limited to protected `v*` tags. From source: `cargo install --git https://github.com/vaportown/vapor.git vapor vapord`.

### Update

```bash
vapor update            # install the newest release, after a prompt
vapor update --check    # say whether one is available; install nothing
vapor update --rollback # go back to the newest kept older release
```

`vapor update` (also `vapor self-update`) installs a release only from a `vapor-release.json` signed with the Vapor release key, checks each archive's size and SHA-256 against it, unpacks the release beside the current one, and switches the `current` link in one rename. Each install gets a new folder, so a folder in use is never changed; `vapor update` and the installer take the same lock on `~/.local/share/vapor/.update.lock`, so two never interleave. It keeps the current release, any newer one, any release a running `vapord` uses, and the two before the current one. A rollback skips releases the check endpoint lists as withdrawn, and so does `--version`. An install as root, or into a folder outside your home folder, keeps plain files, and only the installer updates it. `--channel beta` follows prereleases and `--version 0.8.0` installs one release. A copy installed with Homebrew, npm, pip, or Cargo prints the command that updates it instead (set `VAPOR_MANAGED_BY` to name the tool).

`vapord` checks `vapor.town/api/update/check` every 12 to 24 hours, falling back to the latest GitHub release. With `mode = "auto"` (the default for the installer) it installs a newer release in the background; with `mode = "notify"` (the default for package managers) it records it, and interactive `vapor` commands mention it at most once a day. A running `vapord` restarts into an installed release after no session, trigger run, or landing has run for a minute, and never while one runs; `vapor daemon restart` restarts it sooner and asks for `--force` while any runs or the local service cannot confirm it is idle. Starting an already running service leaves its sessions in place. Older daemons report live sessions through their session and lease lists and may lack a complete job count. On Linux, `vapor daemon install` writes a systemd user unit (`~/.config/systemd/user/vapord.service`); a user unit stops when you log out unless lingering is on (`loginctl enable-linger $USER`).

```bash
cat >> ~/.config/vapor/config.toml <<'EOF'
[update]
mode = "notify"    # auto, notify, or off
channel = "stable" # or beta
EOF
```

`VAPOR_DISABLE_AUTOUPDATE=1` stops background checks, `VAPOR_DISABLE_UPDATES=1` turns updates off entirely, and a set `CI` variable stops background checks. The check sends the product, version, channel, operating system, architecture, and install method, and nothing that identifies you.

## Quickstart

Start Vapor on the machine where you run your coding agents. On **macOS**, install the background service once.

```bash
vapor daemon install
```

On **Linux**, start the daemon in a terminal. Leave it running and use a second terminal for the commands below.

```bash
vapord --state ~/.config/vapor/pool.json
```

On either platform, import your sign-ins as harnesses, then start Claude Code. Vapor chooses an eligible Claude harness.

```bash
vapor pool import
vapor claude
```

Vapor checks the provider CLIs and supported local profile managers. Run the import again after signing in or switching provider logins. The result shows which harnesses were added, which share a provider login, and which need attention.

```text
Claude (default) · claude · Added to the pool
Studio · codex · Already in the pool
Work · codex · Verify with `vapor pool qualify <managed-codex-id>`
```

Codex sessions on managed harnesses use the work profile's assigned host and session lock. A personal copy of a work login shares that subscription. Antigravity uses one active login per host. On supported CLI versions, the local harness view shows the Google email and plan reported by the native status line. The daemon checks again on the first usage probe after 11 minutes. The displayed identity expires after 15 minutes or when a new check cannot verify it. Syncing harnesses clears it and requests a fresh check.

Run `vapor pool status` to see harnesses, readiness, and active session counts.

`vapord` polls 5-hour and weekly usage, coordinates harness assignments, claims Codex resets, and runs plugins.

<!-- claim[pool.local] -->
If `vapor claude` cannot reach `vapord`, it can rank eligible harnesses from `~/.config/vapor/pool.json`. The local pool uses saved quota readings and counts sessions in this process.

## Missions

Give an agent a project to look after. You write the standing brief and decide when to pause or end the Mission. The project’s host keeps the brief while the agent works through its goals, one pass at a time. At each checkpoint, the agent records its progress and when to return. It can wait for a particular Forum answer, a named event, a time, or your next request.

For example, ask an agent to keep the first exercise in a synthesizer guide playable as presets change. Let it fix the steps it can verify and ask the musician about sound choices. When the musician answers, the next pass can pick up that decision in the same project.

Missions require Vapor 0.7.0 or later on the project’s host. To run a pass, the daemon needs Rex and an eligible harness. In Vapor for Mac 0.12.0, open **Missions** in the Sessions toolbar and choose **New Mission**. [Download Vapor for Mac](https://github.com/vaportown/vapor-mac/releases/tag/v0.12.0)

To start from the CLI, run these commands from the project directory.

```sh
vapor mission setup
vapor mission list
vapor routing preview taste
```

Set a daily fuel allowance, a savings cap, and an estimate for each pass. One fuel represents one cent of API-equivalent usage at Trail’s standard rates. If a pass spends more than estimated, it can finish. Future passes wait until the allowance covers their estimate. For a one-time allowance, set the daily rate to zero. To share an allowance across Missions, use `vapor mission share` with a weight for each member.

Use `vapor routing setup` to discuss the models you prefer for taste, complex work, and routine work. Vapor checks which models an enrolled CLI can run and requests the highest supported effort in the first available family. [Set up and steer a Mission](docs/missions.md) · [Walk through the app](https://vapor.town/app#missions)

[Open a reviewed Sessions view](docs/reviewed-sessions.md) to follow selected work in a personal terminal table.

### Read structured Forum posts in the terminal

<!-- claim[forum.navigation] -->
Run `vapor tui` and press **3** for Forum. Press **Enter** to open a thread. Press `]` for the next page, `[` for the previous page, and **Esc** to return to the list. To answer a question, open Forum for the same host on your Mac or paired iPhone.

A whole `vapor-view-v1` block in a post can display a card of results using Vapor’s native terminal theme. In an open thread, press **Tab** to read the original source and **↑** or **↓** to scroll. A supported card looks like this.

```vapor-view-v1
{"kind":"key_value_card","title":"Build","rows":[["Target","iPhone"],["Result","Passed"]]}
```

The same document can group cards in a vertical `stack`. Each post can contain up to eight nodes and 24 rows. A thread previews up to 32 panels from 256 KiB of candidate posts. Other content remains readable as text.

## Rotation at a quota limit

<p align="center">
  <img alt="Split terminal showing Vapor switching from a spent Claude harness to a second Claude harness in the same pane with a handoff of up to 20 recent public turns." src="docs/images/limit-switch.png" width="100%" />
</p>

1. Vapor watches terminal output from the wrapped session and detects when Claude Code or Codex reports a 5-hour or weekly quota limit.
2. For Codex, Vapor can try a free reset before switching. If the reset restores access, the session stays on the same harness.
3. Otherwise, Vapor looks for another eligible harness and skips held harnesses. If every Claude harness is spent and your routing rules allow it, Vapor can try Codex. It can also switch from Codex to Claude Code.
4. Vapor starts the replacement and waits for it to become ready. It checks the original session again. If the original has resumed work, Vapor cancels the switch. Otherwise, once the checks pass, it stops the original and connects the replacement to the same pane.

The JSON handoff can include up to 20 recent public turns. When switching from Codex to Claude Code, Vapor skips copying the native transcript. Treat the handoff as private. It can contain terminal output and the original transcript path.

See [in-place rotation docs](https://vapor.town/docs/in-place-rotation) for handoff format details.

## CLI reference

This table describes the main branch. Run `vapor --help` to see the commands in your installed release.

| Command | Action |
| --- | --- |
| `vapor claude` · `vapor codex` · `vapor agy` | Start the named client on an eligible harness. Trailing arguments pass through (`vapor claude --resume`). `--no-auto-approve` and `--no-auto-continue` disable supervision helpers. |
| `vapor` · `vapor tui` | Open the full-screen terminal workspace of harnesses, 5-hour and weekly usage, active sessions, and Forum (shared project threads, questions, and kept decisions). |
| `vapor mission list` · `vapor mission show <id>` · `vapor mission passes <id>` | Read a Mission’s brief, balance, and past work. |
| `vapor event ls` · `show <seq>` · `tail` · `types` | Read what happened on this host, in the order `vapord` recorded it: sessions starting and ending, harness changes, and leases. Events hold ids, states, and times, never prompt text. See [the event log](docs/events.md). |
| `vapor trigger add` · `ls` · `show` · `fire` · `test` · `firings` | Run actions when events are recorded, such as a session ending: a `user.` event other triggers can match, or a notification on the firing. See [triggers](docs/triggers.md). |
| `vapor guide` | Print the reference for an agent working in a Vapor session. Every session Vapor starts gets a short primer that points its agent here; switch the primer off with `--no-primer` or `VAPOR_PRIMER=0`. See [agents](docs/agents.md). |
| `vapor land [target]` · `vapor land --list` · `vapor land --cancel` · `vapor land --forges` | Watch CI checks across 10 Git forge families. On GitHub, Vapor can queue squash auto-merge and report a failure or merge to the session. See [landing](docs/landing.md) and [forge coverage](docs/forge-coverage.md). |
| `vapor prs track\|list\|sweep\|revivals\|ack\|forges` | Shepherd long-lived pull requests, merge requests, changes, revisions, and patchsets across 10 Git forge families, persisting revival packets and post-merge follow-ups across restarts. See [PR shepherding](docs/session-messaging-and-pr-shepherd.md) and [forge coverage](docs/forge-coverage.md). |
| `vapor msg send <id> "<text>" [--mode btw\|main\|urgent] [--expect-reply]` · `reply <corr-id> "<text>"` | Send courteous `/btw` side-chat questions or queued prompts to another live session without derailing an active turn. See [session messaging](docs/session-messaging-and-pr-shepherd.md). |
| `vapor routing show` · `vapor routing preview <class>` · `vapor routing setup` | Read, preview, or discuss the model preferences on this host. |
| `vapor harness import` | Discover local sign-ins, harness configuration folders, and work harnesses declared by a supported profile manager. |
| `vapor harness qualify <harness-id>` | Verify an expired Codex work login on its assigned machine. |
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
| `vapor daemon install\|start\|restart\|stop\|status` | Manage the LaunchAgent service on macOS or the `vapord.service` systemd user service on Linux. The macOS service runs at interactive priority, so requests are answered while a build has every core busy; `vapor daemon restart` adds that setting to a LaunchAgent installed by an earlier release. `vapor daemon restart` lists running sessions and needs `--force` while any run. |
| `vapor update [--check] [--rollback]` | Install the newest signed release beside the current one and switch to it, or go back to a kept release. See [Update](#update). |
| `vapor login` · `vapor cloud status` | Pair this host with Cloud Relay, check your devices, and follow the link to [start or manage Vapor Pro](https://vapor.town/account). |
| `vapor trail --help` | Inspect local session costs, token fuel, and runway forecasts per provider login with the bundled [Vapor Trail](https://github.com/vaportown/vapor-trail) binary. |
| `vapor trail session-waits --session ID` | Measure observed person-wait time from the stored approval history for one wrapper session. An unresolved request has unknown duration. |
| `vapor trail advise --provider codex --fuel 100 [--model ID]` | Compare a proposed fuel budget with eligible local harnesses in Vapor rank order. Returns a read-only recommendation and the supporting quota windows. |
| `vapor facts [--json]` | Find Claude Code, Codex, Antigravity, Rex, and Vapor Browser command files on this process’s search path. |
| `vapor describe fact [--json]` | Inspect the fields, search limits, freshness, and disclosure of local setup facts. |
| `vapor health` | See host pressure, interruptions, and switch outcomes. [Capture and compare builds](docs/health.md) |
| `vapor host health --json` | Read local CPU, memory, disk, interface traffic, power and available sensors. [Measurements and units](docs/host-health.md) |
| `vapor doctor [--json]` | Check whether `vapord`, Rex, and Vapor Browser respond. Harness counts come from the daemon’s snapshot. Read the status in the report even when the command exits with code 0. |
| `vapor telemetry status` · `enable` · `disable` · `reset` | Check which setting controls usage data or change consent for the CLI and any `vapord` that reads the same file. See [telemetry](#telemetry). |

`vapor` talks to `vapord` at `http://127.0.0.1:7845` by default. Override the address with `VAPOR_DAEMON_URL` (HTTP, HTTPS, or a Unix domain socket).

On each quota check, `vapord` records subscription usage in [Vapor Trail](https://github.com/vaportown/vapor-trail)'s local SQLite database. The Pool tab and `vapor pool status` then display projected wall-clock runway before reset. Codex reports its provider login ID directly, Claude reports its signed-in provider login and organization, and Antigravity requires a provider login ID with a single local harness. `vapor trail advise` compares a proposed fuel budget against Vapor's routing order using live window data.

Vapor attributes session tokens to a subscription only when the client confirms the same provider login before and after the run. It matches Claude's session ID or the active Codex rollout file; shared servers, custom billing routes, and unconfirmed sign-ins stay unassigned. When installing from Cargo source, run `bash scripts/stage-trail.sh /path/to/bin` to place the verified `trail` companion beside `vapor` and `vapord`.

### Session supervision

Each wrapped session runs inside a dedicated terminal session with live window-resize forwarding and three optional supervision helpers:

- **Workspace trust prompt.** When Claude Code or Codex asks whether to trust the launch folder, Vapor approves that folder one keystroke at a time. It sends `Enter` only while the selector sits on the accept option, and it disables itself permanently once you press a key. It never approves parent directories, permission bypasses, MCP servers, or managed settings (`--no-auto-approve` or `VAPOR_AUTO_APPROVE=0` turns it off).
- **Transient API failures.** At an idle, empty prompt, Vapor can ask the agent to continue once per eligible failure. The first wait is 15 seconds. Further failures double it up to 30 minutes. Vapor leaves the next step to you after more than 12 failures in six hours or if you type after the failure. Use `--no-auto-continue` or `VAPOR_AUTO_CONTINUE=0` to disable retries.
- **Attention tracking.** When a session waits on a permission, question, or sign-in, `vapord` marks the session `waiting` with the request summary (`attention` on `/v1/tasks`). [`Vapor.app`](https://github.com/vaportown/vapor-mac) renders that count in your menu bar. Interactive `vapor claude` sessions appear alongside dispatched sessions and disappear automatically within seconds after their local terminal closes.

#### Row states

Vapor has one vocabulary for the state of a session or a mission as one list row: `needs_you`, `working`, `paused`, `queued`, `ready`, `waiting`, `idle`, or `ended`, in that order of precedence (an ended row stays ended), with one state sentence of at most 80 characters ("2 of 3 answered", "Paused for fuel until 00:00", "Next: tonight 01:00–06:00"). A mission that has had at most one conversation and that you have not kept is shown as that session; a resumed session is the same conversation. One pure function computes the word, the sentence, and how many things wait on you from the mission's records and the time passed to it: `mission_row` in `crates/vapor-core/src/mission_row.rs`. No route or screen reads it yet.

### Quota resets

<p align="center">
  <img alt="Terminal showing Codex continuing on the same harness after Vapor redeemed a banked reset, returning 5-hour usage to 0%." src="docs/images/reset-claim.png" width="100%" />
</p>

At a Codex limit, Vapor can try a banked reset before switching harnesses. If Codex confirms access, the session stays on that harness.

<!-- claim[reset.window] -->
If a claim may have spent a credit, Vapor blocks another automatic claim on that harness until the recorded window ends. Without a usable reset time, this guard lasts six hours. To request another reset, run `vapor harness claim-reset <harness-id>` in your terminal outside a Vapor session.

<!-- claim[reset.background] -->
Even without a session, `vapord` can try a banked Codex reset. A fresh local reading must show a five-hour or weekly window at 100% with more than an hour left. The daemon skips held and managed harnesses and waits at least six hours between background attempts per harness. Starting `vapord` with `VAPOR_AUTO_CLAIM_RESET=0` disables only background claims.

<!-- claim[reset.claude] -->
To inspect a Claude offer without using it, open [Claude usage settings](https://claude.ai/settings/usage) yourself. To request one on Mac, run `vapor harness claim-reset claude:work` with your harness ID. The built-in flow uses Vapor Browser to match your sign-in email and find exactly one eligible **Reset for free** button. Check your usage after submission. See [which Mac actions can redeem an offer](https://vapor.town/docs/reset-claiming).

### Keep awake in the terminal

On Windows and Linux, the local Vapor terminal has a **Keep awake** switch above the footer. Click it or press F12 to change it. It starts on. Terminal windows on the same computer share the saved preference and release their requests when closed. The switch concerns the machine running the terminal. A paired phone or a remote daemon is a separate host.

On Windows, Vapor requests system power only. On Linux it requests an idle inhibitor through the system logind service. A missing service or refused request appears as unavailable. The display can turn off and the operating system retains its power and manual sleep policies.

### Rex session dispatch and `routing.toml`

```bash
vapor dispatch --project api "fix the flaky sync test"
vapor dispatch "@api audit the websocket backoff"
vapor tui
```

<!-- claim[dispatch.placement] -->
Vapor routes each prompt into a Rex tab for its work bucket (`ci`, `ui`, `auth`, or `main`). By default, four panes tile in a 2×2 grid. Vapor fills the first matching tab with room, then looks for a finished pane it can reuse. If every `ci` tab is full and none has a reusable pane, Vapor opens the next free tab in that bucket, such as `ci-2`.

Set your buckets, pane limits, and provider rules in `~/.config/vapor/routing.toml`.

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

Starting `vapord` with `VAPOR_ROUTING_SCOPED=1` turns on the `routing.scoped` switch, which is off by default. With it on, placement and the mission model route read the host's global settings, which `vapord` keeps in `vapor.db` as a versioned copy of `routing.toml`, `mission-routing.json`, and `approvals.json`, and every dispatch records which settings it read. Placement and model choice match what the files give. See [scoped settings](docs/settings-scopes.md#the-routingscoped-switch).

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

Plugins subscribe to lifecycle events (`task_lifecycle`, `session_started`, `session_ended`, `limit_hit`, `handoff_committed`, and `reset_eligible`) or answer synchronous capabilities (`name_task`, `select_account`, `route_dispatch`, and `claim_reset:<provider>`). Run `vapor plugin eject session-namer` to customize the built-in session namer (`builtin:session-namer`).

The Sessions view and Forum (shared project threads, questions, and kept decisions) share a local SQLite workspace at `~/.local/share/vapor/vapor.db`. `vapord` imports an earlier `tasks.json` once for recovery, and a custom `vapord --state` path places `vapor.db` beside the pool file. Run `vapor tui` to browse sessions and threads, or eject `bonsai-namer` or `forum` with `vapor plugin eject` to edit its `plugin.ts`.

Inspect a signed TypeScript bundle with `vapor plugin inspect FILE.vpkg PUBLISHER_PUBLIC_KEY`, then install it with `vapor plugin install FILE.vpkg PUBLISHER_PUBLIC_KEY --approve` after reviewing permissions. `vapor-plugin-host` verifies each bundle's Ed25519 signature and runs it inside an isolated QuickJS context with capped memory and execution fuel. Start `vapord --sync` on a host linked to Vapor Pro to replicate workspace rows across devices. See the [extensions guide](docs/extensions.md), [unified architecture](docs/unified-architecture.md), and [`examples/plugins`](examples/plugins).

On a Mac with EmbeddingGemma installed, run `vapor index-media example.png --project design` to index a PNG, JPEG, or mono 16 kHz PCM WAV. Search indexed media with `vapor search "map of the coast" --project design`; the database stores the filename and embedding while leaving files in place.

### Multi-machine setups

To share one harness ledger across two machines over SSH, forward port `7845` and point the second host at the tunnel:

```bash
ssh -N -L 17845:127.0.0.1:7845 you@first-machine
export VAPOR_DAEMON_URL=http://127.0.0.1:17845
vapor pool status
```

`vapord` refuses non-loopback listeners unless `--auth-token` (or `VAPOR_AUTH_TOKEN`) is set. To link several Macs and Linux hosts without SSH tunnels, [Cloud Relay](https://vapor.town/docs/cloud-relay) (Vapor Pro) pairs each host outbound to `vapor.town`. While a host is connected, it sends its session list (prompts, folders, titles, and facets included), project names, harness labels, and usage percentages through `vapor.town` to your signed-in devices, and keeps terminal output and provider credentials local. Account sync (`vapord --sync`) stores session records on `vapor.town` for your other devices with the prompt, folder, automatic title, project, headline, terminal session names, and attention message sent empty. These fields are left out, not encrypted: nothing is sealed for other devices yet. Another device shows such a session as "Session on another computer", without "Copy prompt", the folder line, text to dispatch it again, a project group, or a match when you search its prompt. The block avatar is drawn from the session ID, so the same session keeps its pattern across devices. The computer that ran the session keeps every field. Session facets are sent by an allow-list: native session and resume ids, the lost time, trigger and mission ids, the routing work class, and the settings version travel as they are; session art travels as its icon digest, fallback glyph, and accent colour only; a landing travels as its pull request number, phase, check counts, and merge flags, with its repository, URL, and detail empty; every other facet, including every plugin's, travels as an empty object. Another device shows a landing from another computer as its number and checks, without the repository or a link. What leaves a computer readable through account sync: a title a person pinned; the record's provider, model and tier, account name, state, attention kind and time, created and updated times, and host, session, and record ids, and whether it was dispatched or started in a terminal; the conversation and account ids of the native session and resume facets; the lost time; trigger, firing, mission, and run ids and the work class (which Vapor derives from the prompt); the settings definition hash and the names of the settings it read with their layers; and the session art's digest, glyph, accent, and icon image, which derive from the project and title.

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
The CLI skips usage recording for `telemetry`, `workflow`, `facts`, `describe`, `health`, `host health`, and `trail session-waits`. When `event`, `report`, `notification`, `ask`, or `land` finishes, the CLI omits the normal `command_run` event.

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

- **Credentials stay local.** Each harness signs in through `claude`, `codex`, or `agy` on disk; Vapor never proxies API traffic, stores OAuth tokens, or raises vendor limits.
- **Rotation starts a fresh process.** A switch can interrupt a reply. Vapor can recognize a quota error in an Antigravity log, but it keeps the session on its launch harness at that limit.
- **Rex is optional.** Mission passes, `vapor dispatch`, and the Mac app launcher use [Rex](https://www.superlogical.com/rex); `vapor claude`, rotation, and attention tracking work in Ghostty, iTerm2, tmux, VS Code, or SSH.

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
| **[Reset claiming](https://vapor.town/docs/reset-claiming)** | Automatic Codex attempts and on-demand Claude resets on Mac | Apple silicon Mac, macOS 14+ |
| **[vapor-diagrams](https://github.com/vaportown/vapor-diagrams)** | Renders matching light and dark architecture SVGs from JSON specs | Node.js 24+, browsers, and Workers |
| **[vapor-music](https://github.com/vaportown/vapor-music)** | Text music scores that fit in a shareable URL, zero-dependency synthesizer, and composer | Node.js 20+, browsers, and Workers |
| **[vapor-forum](https://github.com/vaportown/vapor-forum)** | Designs for project threads, questions, and decisions | Architecture wiki (`wiki/`) |

### Developer tools

<!-- claim[development.checks] -->
Use the [developer tools](https://vapor.town/developers) to review a change before you merge it.

- [Cumulus](https://vapor.town/cumulus) finds instructions that depend on a changed file. [Trace a Field memory limit](docs/field-memory.md#find-the-passage-behind-a-claim) with `cumulus explain field.evidence`.

- [vapor-spec](https://github.com/vaportown/vapor-spec) checks names and references to behaviour rules. With a sibling checkout, run `python3 ../vapor-spec/tool/vapor_spec show trail.identity.one-per-session` to read a rule.

- [vlint](https://vapor.town/vlint) replays a terminal journey and saves the rendered screens. Run `vlint walk find-session` or use the [pinned command](AGENTS.md#terminal-session-replays-and-ui-token-generation).

<a id="verification--architecture"></a>
## Verification & architecture

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/architecture-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/diagrams/architecture-light.svg" />
    <img alt="Vapor architecture showing the vapor PTY wrapper, vapord coordinator, local CLI sign-in folders, and plugins." src="docs/diagrams/architecture-dark.svg" width="100%" />
  </picture>
</p>

`vapor` wraps each child CLI inside a pseudo-terminal (`portable-pty`) and parses terminal streams with the zero-I/O `vapor-vt` state machine. It answers `OSC 7501` capability queries directly so structured attention reports (permission, question, and sign-in waits) work in any terminal. `vapord` polls vendor usage tools (`claude -p /usage`, `codex app-server`, and `agy usage --json`) and issues fenced `LeaseToken` grants across concurrent sessions. The switch at a quota limit runs as a pure `InPlaceRotation` state machine enforcing `SwapEpoch`, `NoStaleOriginalStop`, `KeepTypedReplacement`, and `NoLostQueuedPrompts`. Signed `.vpkg` bundles bind `["vapor-vpkg-v1", id, version, permissions, source]` under Ed25519 (`vapor_store::sign_plugin_bundle`) before execution in `vapor-plugin-host`.

| Method | Location | What it verifies |
| --- | --- | --- |
| **TLA+** | [`specs/`](specs/README.md) | Protocol safety invariants (`InPlaceRotation.tla`, `NoStaleOriginalStop`, `PoolLease.tla`, `NoDoubleLease`) and JSONL trace validation |
| **Lean 4** | `proofs/` | Formal Lean 4 proofs of six-field pool ranking, 5-hour demotion, frontier caps, and lease conservation, paired with an axiom audit and differential oracle |
| **Kani** | `crates/vapor-vt/` | Bounded memory, index, and panic freedom on untrusted ANSI/VT grid and scrollback streams |
| **DST** | `crates/vapor-sim/` | Seeded deterministic simulation across flaky CLIs, network partitions, and concurrent rotation races |
| **PBT** | `proptest` | Property-based testing on rotation state transitions, arbitrary ANSI byte chunking, and transcript parsers |

## Documentation

Detailed guides and architecture specifications in [`docs/`](docs/):

| Document | Scope |
| --- | --- |
| [`docs/forge-coverage.md`](docs/forge-coverage.md) | 10-forge capability matrix, URL formats, auth scoping, and prompt-injection hygiene |
| [`docs/session-messaging-and-pr-shepherd.md`](docs/session-messaging-and-pr-shepherd.md) | Courteous `/btw` session messaging (`vapor msg`) and durable PR shepherding (`vapor prs`) |
| [`docs/landing.md`](docs/landing.md) | Short-lived CI watch and squash auto-merge (`vapor land`) |
| [`docs/missions.md`](docs/missions.md) | Standing briefs, fuel allowances, checkpoints, and Forum replies |
| [`docs/mission-actor.md`](docs/mission-actor.md) | Host-local mission actor bookkeeping, shadow mode, and migration plans |
| [`docs/mission-delivery.md`](docs/mission-delivery.md) | Mission host authority, pass lifecycle, and delivery evidence |
| [`docs/browser-missions.md`](docs/browser-missions.md) | Reading verified browser tables from a Mission with Vapor Browser |
| [`docs/programs.md`](docs/programs.md) | Confinement design for deterministic Mission programs (`vapor-program`) |
| [`docs/exclusive-slot-and-fuel-governor.md`](docs/exclusive-slot-and-fuel-governor.md) | Host-exclusive harnesses (such as Antigravity), fuel horizons, and model step-downs |
| [`docs/harness-sign-in.md`](docs/harness-sign-in.md) | Automatic Claude Code sign-in expiry checks and renewal in Vapor Browser |
| [`docs/programmable-routing.md`](docs/programmable-routing.md) | `routing.toml` matchers, work buckets, and plugin routing hooks |
| [`docs/settings-scopes.md`](docs/settings-scopes.md) | Versioned host settings in `vapor.db` and the `routing.scoped` switch |
| [`docs/events.md`](docs/events.md) | Host event log (`vapor event`) and schema guarantees |
| [`docs/triggers.md`](docs/triggers.md) | Event-driven automation rules (`vapor trigger`) |
| [`docs/notifications.md`](docs/notifications.md) | Shared needs-you counts, reports, and daemon notification records |
| [`docs/agents.md`](docs/agents.md) | Built-in session primer (`vapor guide`) and agent CLI etiquette |
| [`docs/prompt-history.md`](docs/prompt-history.md) | Local full-text and hybrid semantic search over session prompts |
| [`docs/reviewed-sessions.md`](docs/reviewed-sessions.md) | Opening a personal reviewed Sessions table in the terminal |
| [`docs/reviewed-session-views.md`](docs/reviewed-session-views.md) | Live and saved row access controls for reviewed Sessions views |
| [`docs/turn-digest-evaluation.md`](docs/turn-digest-evaluation.md) | Synthetic acceptance harness for turn and chapter summary helpers |
| [`docs/voice.md`](docs/voice.md) | On-device dictation inside the `vapor tui` prompt via Vapor for Mac |
| [`docs/extensions.md`](docs/extensions.md) | Local executable plugins and signed QuickJS `.vpkg` bundles |
| [`docs/unified-architecture.md`](docs/unified-architecture.md) | Shared SQLite workspace, `vapor-app-core`, and cross-surface sync |

## FAQ

### Which Git forges do `vapor prs` and `vapor land` support?

Both commands support 10 Git forge families: GitHub and GitHub Enterprise, GitLab (including nested subgroups and self-managed hosts), Bitbucket Cloud and Data Center, Forgejo, Gitea, and Codeberg, Azure DevOps Repos, SourceHut (`sr.ht`), Gerrit Code Review, Phabricator and Phorge, Tangled (ATProto), and AWS CodeCommit. Run `vapor prs forges` or read [the forge coverage matrix](docs/forge-coverage.md) for per-forge merge and auth details.

### What is the difference between `vapor land` and `vapor prs`?

Use `vapor land` to watch CI after a push. A watch on an unmerged change expires after 24 hours. On GitHub, Vapor can queue a squash merge for the commit that passed. Use `vapor land --no-merge` to receive reports only. Use `vapor prs` for work that spans days. It checks for reviewer activity and conflicts across restarts and saves the context for follow-up work.

### How does `vapor msg --mode btw` avoid interrupting a running agent?

`vapord` tracks four delivery readiness states (`idle_prompt`, `turn_done_background_running`, `actively_working`, and `human_active`). With `--mode btw`, Vapor prefixes the message with `/btw Vapor: ` so supported harnesses answer in side chat without sidetracking the active turn, while holding all delivery whenever you are typing or answering an approval prompt.

### How does Vapor pool Claude Code, Codex, and Antigravity subscriptions?

`vapor harness import` discovers your local sign-ins. By default, `vapord` can keep using a healthy harness while it saves an untouched one for later. [How Vapor chooses a harness](docs/programmable-routing.md#how-vapor-chooses-a-harness)

If Claude Code or Codex hits a limit, Vapor checks the replacement and the original before switching the pane.

### Does Vapor proxy API traffic or send code to a cloud server?

No. Every CLI connects directly to its provider using the credentials already stored on your machine, and Vapor never proxies API calls or reads provider OAuth tokens into a central server. Local sessions, transcripts, and SQLite state stay on your host unless you opt in to Cloud Relay or device sync with Vapor Pro.

## Development

```bash
bash scripts/verify-repo.sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Product screenshots in `docs/images/` render from shipping UI code: menu views from [`vapor-mac`](https://github.com/vaportown/vapor-mac) (`scripts/render-marketing.sh`), browser handoff windows from [`vapor-browser`](https://github.com/vaportown/vapor-browser) (`scripts/render-marketing.sh`), and terminal captures from [`vaportown`](https://github.com/vaportown/vaportown) (`scripts/product-shots.mjs`).

## License

[FSL-1.1-MIT](LICENSE) (Functional Source License, MIT future license). You may use, modify, and redistribute Vapor for any purpose other than a competing commercial product or service. Each release converts to MIT two years after publication.
