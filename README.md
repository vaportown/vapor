# Vapor

Run Claude Code, Codex, Antigravity, and OpenCode from one prompt. Vapor starts each agent in its own [Rex](https://www.superlogical.com/rex) pane, shows which ones need an answer, and says when your usage will run out.

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/images/screen-light.png">
  <img alt="Vapor in a wide Rex pane. At the left, the prompt, two requests, missions, and the usage of each login. In the middle, one permission request in full, with its answers. At the right, all sessions." src="docs/images/screen.png">
</picture>

Run `vapor` in any Rex pane on macOS or Linux. One screen opens, in a Rex group of its own:

- **The prompt.** Type what you want and press Enter. The session starts in the background, and you stay at the prompt. Tab opens a board to choose the client, the model, and the effort.
- **What needs you.** Permission requests and questions wait under the prompt. Vapor checks that the pane still shows the same request before it sends your answer.
- **Sessions.** Enter brings a session's pane forward. Search covers titles and [chapter summaries](docs/prompt-history.md), also of closed sessions. After a restart of Rex, Vapor offers to reopen the sessions that ended with it.
- **Missions.** A [mission](docs/missions.md) goes on until you stop it. Its manager starts sessions, checks their work, and tries another way when one fails.
- **Usage.** One line says when all your subscriptions will be empty, or how much will expire unused. Under it, each one shows what is left and when it resets.

A wider window adds columns at the right. From 100 columns on, a preview shows the whole request, or the chapters and latest steps of the session you point at. From 150 columns on, all sessions stand beside the preview. From 220 columns on, they stand side by side, each with a summary and, if there is room, what it did last.

At a usage limit, a session goes on in the same pane with another subscription that has room.

## Install

You need a Mac with Apple silicon, or Linux on x86-64 or ARM64. Install [Rex](https://www.superlogical.com/rex/docs/installation) and a coding client there, and sign in to the client.

### Ask your agent

> Check whether Rex, Vapor, and my coding client are installed on this machine. Show me what is missing. Ask before installing software or starting a service. Leave sign-in to me. Then run `vapor harness status` and tell me which logins are ready.

### Install by hand

The installer fetches a [published release](https://github.com/vaportown/vapor/releases). To run this checkout instead, [build from source](#build-from-source).

```sh
(setup=$(curl -fsSL https://vapor.town/install.sh) &&
  sh -c "${setup:?}" sh --open)
```

The installer checks the release against the withdrawal list from vapor.town. If it can't read the list, try again later. It downloads the archive and its SHA-256 checksum over HTTPS and checks that they match. The first install relies on those checks. Later, `vapor update` verifies the release manifest's signature.

The default install directory is `~/.local/bin`. If your shell cannot find Vapor, run `export PATH="$HOME/.local/bin:$PATH"` and try `vapor --version`.

## Add your logins

The installer opens Vapor. To open it again, run `vapor` in a Rex pane. On a new machine, the screen lists Claude Code, Codex, and Antigravity, and says which ones are signed in. Press Enter to add those logins, or to sign in to a client. Vapor also installs a service that runs its daemon while you are logged in to the computer.

A login is one subscription set up on this machine. Commands call it a harness. Two logins of the same subscription share its limits. See [Claude Code sign-in](docs/harness-sign-in.md) if a login is about to expire.

To set up a machine without the screen, run these commands. `vapor harness login` starts the client's own sign-in, so Vapor never sees your password.

```sh
vapor daemon install
vapor harness login claude
vapor doctor
```

`vapor doctor` names the fix for each problem it finds. On Linux without a systemd user session, run `vapord --state ~/.config/vapor/pool.json` in a second terminal in place of `vapor daemon install`, and leave it running.

## Start a session

Open a Rex pane in your project folder and run `vapor`. An empty prompt takes that folder. From your home folder, the prompt keeps the last one you used. The line under the prompt names the client, model, effort, and folder that Enter will use.

Names after `@` change that line without the board. This prompt starts Codex with its Sol model at maximum effort, in a folder called `api`:

```text
@sol @max @api fix the flaky upload test
```

[The guide](https://vapor.town/docs) lists the names and the keys. A click or a tap works too.

To start a client in the pane you are in, name it:

```sh
vapor claude
```

`vapor codex` and `vapor agy` work the same way. The second one starts Antigravity. [OpenCode](docs/opencode.md) uses Ollama or OpenRouter in place of a subscription. `vapor harness status` shows which logins have room.

### Permission requests

In a new session, the client's own review, a fixed rule, or a model on another of your logins can allow a request once, without you. Fixed rules keep money, secrets, and big deletes from that model. Vapor never refuses a request: the rest waits for you on the screen. If Vapor can't read the choices with certainty, open the pane. You can also [answer from another terminal](docs/notifications.md).

To answer every request yourself, start a session with `--approvals off`, or put this in `~/.config/vapor/approvals.json`:

```json
{ "mode": "off" }
```

### At a usage limit

Vapor looks for another login of the same client, and then for one of another client. A switch can start a new conversation in the same pane. Review the handoff before relying on context from the previous client. When no login has room, the session waits until one has. OpenCode sessions stay with the model you chose.

Reviews of requests, mission managers, and the summaries that you allow run on your own logins and count against their limits.

## Work with an agent

Run `vapor guide` for [the instructions available inside a session](docs/agents.md). Use `vapor land --no-merge` to [watch GitHub checks](docs/landing.md) without authorizing a merge. The [event log](docs/events.md) distinguishes a request someone saw from one they answered.

## Update

If you installed Vapor with the script, `vapord` checks for updates 2 to 10 minutes after it starts, then every 12 to 24 hours. It installs signed releases in the background. Your sessions keep running while `vapord` restarts. To get notifications without automatic installs, put this in `~/.config/vapor/config.toml`:

```toml
[update]
mode = "notify"
```

Run `vapor update --check` to see what's available and `vapor update` to install it. If your release was withdrawn, `vapor update` returns to an older release and keeps your update settings. If a package manager owns the installation, follow the instructions it reports.

Run `vapor update --rollback` to return to a previous release and pause automatic installs. Vapor picks the most recent one it kept, skipping known withdrawals. If Vapor can't change the setting, it tells you how to set `notify` by hand. When you install a newer release with `vapor update`, the new daemon restores your previous update mode on startup unless you changed it.

In its sessions, Vapor turns off Antigravity's own updater and Codex's question about updates. While you are signed in, `vapord` runs `agy update` and `codex update` in the background, at most every six hours. It updates only the copies that their own installers made. If you installed Codex another way, or chose a release, run `codex update` yourself. `vapor doctor` tells you if the last update failed.

## Usage data

After a notice at the first run, official releases send command names, their outcomes, the version, and the operating system to vapor.town. They also send crash reports. Usage data leaves out your prompts, terminal output, file names, and project names. The [privacy page](https://vapor.town/privacy) has the details. To send nothing, run:

```sh
vapor telemetry disable
```

`DO_NOT_TRACK=1` does the same for the programs that inherit it.

## Build from source

Use stable Rust, a C compiler, and SQLite development headers on GNU/Linux. These commands build the local programs and show the CLI help without replacing an installed release.

```sh
cargo build --locked --bin vapor --bin vapord
./target/debug/vapor --help
```

With a daemon of the same version running, `./target/debug/vapor --here` opens the screen in the Rex pane you are in.

Read [the product spec](SPEC.md) for the behavior under test and [the contributor guide](AGENTS.md) for crate ownership, verification, and landing.

## License

Vapor is source available under [FSL-1.1-MIT](LICENSE).
