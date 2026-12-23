# Changelog

The [release page](https://github.com/vaportown/vapor/releases) describes the versions before 0.8.0.

## 0.8.1 (prerelease)

23 December 2026. Vapor 0.7.85 stays the latest release. Sessions of 0.8.0 change to 0.8.1 by themselves when they rest.

### Sessions at a limit

- A Codex session goes on in the same conversation on its next login, as a Claude Code session does. Both stay in the folder or worktree where they work.
- When a session has to start a new conversation, the client goes on with the work that was cut off. After a finished answer or an open question, it recaps instead.
- A full five-hour limit alone never uses up a free reset. Vapor claims one when a full week stops work, or when the offer is about to expire.
- When the screen of a client contradicts what Vapor read, Vapor has the client draw it again.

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
