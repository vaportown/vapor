# Vapor

Start a coding session in [Rex](https://www.superlogical.com/rex), answer a question, and return to the pane where the work is running. Vapor runs alongside Claude Code, Codex, Antigravity, and OpenCode on macOS or Linux.

```sh
vapor harness status
vapor codex --approvals off
```

The first command shows which subscription logins have room. The second starts Codex and leaves permission requests to you. Use `vapor claude` for Claude Code or `vapor agy` for Antigravity. [OpenCode](docs/opencode.md) uses Ollama or OpenRouter separately.

## Install

Install Vapor on the machine running Rex and your coding client. Sign in through the client you want to use.

### Ask your agent

> Check whether Rex, Vapor, and my coding client are installed on this machine. Show me what is missing. Ask before installing software or starting a service. Leave sign-in to me. Then run `vapor harness status` and tell me which logins are ready.

### Install by hand

The installer fetches a [published release](https://github.com/vaportown/vapor/releases) for Apple silicon Macs or Linux on x86-64 or ARM64. To run this checkout instead, [build from source](#build-from-source).

```sh
(setup=$(curl -fsSL https://vapor.town/install.sh) &&
  sh -c "${setup:?}" sh --open)
```

The installer checks the release against the withdrawal list from vapor.town. If it can't read the list, try again later. It downloads the archive and its SHA-256 checksum over HTTPS and checks that they match. The first install relies on those checks. Later, `vapor update` verifies the release manifest's signature.

The default install directory is `~/.local/bin`. If your shell cannot find Vapor, run `export PATH="$HOME/.local/bin:$PATH"` and try `vapor --version`.

## Quickstart

The installer opens Vapor. To open it again, run `vapor` in a Rex pane. On a new machine, the screen lists Claude Code, Codex, and Antigravity, and says which ones are signed in. Press Enter to add those logins, or to sign in to a client. Vapor also installs a service that runs its daemon while you are logged in.

To set up a machine without the screen, run these commands. `vapor harness login` starts the client's own sign-in, so Vapor never sees your password.

```sh
vapor daemon install
vapor harness login claude
vapor doctor
```

`vapor doctor` names the fix for each problem it finds. On Linux without a systemd user session, run `vapord --state ~/.config/vapor/pool.json` in a second terminal in place of `vapor daemon install`, and leave it running.

A harness is a client profile Vapor can use to start a session. Two profiles signed in to the same subscription share its limits. See [Claude Code sign-in](docs/harness-sign-in.md) if a login is about to expire.

### Start a session

Open a Rex pane in your project folder and run `vapor`. An empty prompt takes that folder. From your home folder, the prompt keeps the last one you used. In the Rex screen, press Tab to choose a client, model, and effort. Check the folder under the prompt before pressing Enter. Rex keeps the order of your groups, tabs, and panes.

- **Needs you** shows the first request, and as many as fit in a large window. From 100 columns on, point at one to see its whole text in a preview. Read it before sending an answer. If Vapor cannot identify the choices, open the pane. You can also [answer a question from another terminal](docs/notifications.md).
- **Sessions** lets you return to a pane or [search titles and chapter summaries](docs/prompt-history.md).
- **Missions** lets you follow a [standing brief](docs/missions.md), pause work, and return to the mission's chat.
- **Usage** shows remaining capacity and resets. Run `vapor harness health` to compare logins.

At a usage limit, Vapor looks for another login for the same client. A switch can start a new conversation in the same pane. Review the handoff before relying on context from the previous client. OpenCode sessions stay with the model you chose.

## Work with an agent

Run `vapor guide` for [the instructions available inside a session](docs/agents.md). Use `vapor land --no-merge` to [watch GitHub checks](docs/landing.md) without authorizing a merge. The [event log](docs/events.md) distinguishes a request someone saw from one they answered.

## Update

Run `vapor update --check` to inspect the available release. Run `vapor update` to review the update or `vapor update --rollback` to return to a retained version. Your sessions keep running while `vapord` restarts. If a package manager owns the installation, follow the instructions it reports.

In its sessions, Vapor turns off Antigravity's own updater and Codex's question about updates. While you are signed in, `vapord` runs `agy update` and `codex update` in the background, at most every six hours. It updates only the copies that their own installers made. If you installed Codex another way, or chose a release, run `codex update` yourself. `vapor doctor` tells you if the last update failed.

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
