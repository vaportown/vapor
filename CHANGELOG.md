# Changelog

The [release page](https://github.com/vaportown/vapor/releases) describes the versions before 0.8.0.

## 0.8.3 (prerelease)

24 December 2026. Vapor 0.7.85 stays the latest release. A copy that follows the stable channel moves to 0.8.3 only when you ask for this version. After the update, the open screen and the sessions of 0.8.0, 0.8.1, and 0.8.2 change to it by themselves. A session that rests with a suggested message in Claude Code's editor changes after your next message.

### New

- **The same instructions and tools on every login.** All logins of a client use the instructions, permission rules, skills, MCP servers, and memory of its first one, so a session works by the same rules wherever it goes on. Vapor asks before it changes a login that has its own, and keeps those files. You can keep a work login separate. No session moves there or away.
- **One rule for the next login.** At a limit, a session goes on at the same model and effort. A login that offers less takes it only if no login of its client offers that model, and the pane says so. Sessions that reach their limit together spread over equal logins. A login that nobody has read yet is read before a session goes there.
- **The free reset first.** When a login's week runs out, Vapor claims its free reset before the session moves. When no login of the client has room, it claims the reset of another one, too.
- **Logins billed per token.** Vapor starts a session there only if you choose that login, or if you have no other. No session moves there by itself.
- **Waiting.** A session that waits names the login that is back first and the time. It waits for its own login if that has room again within ten minutes.
- **Long requests.** Vapor reads a request that is longer than its pane on a larger screen and decides about it as about any other. A change to a file that is longer than its pane waits for you.
- **Requests in Antigravity.** Vapor answers the routine ones in Antigravity's own menu. In 0.8.2, each one waited for you.
- **Added folders.** A folder that you added with `/add-dir` or `--add-dir` opens on the next login, too.

### Fixed since 0.8.2

- Claude Code suggests your next message in its empty editor, and Vapor took that for a draft. Messages, moves, and the change to a new version waited. The editor counts as empty.
- In Rex, a session whose sign-in had ended stood still. It moves to another login, or goes on once you have signed in again.
- If you opened a conversation with `/resume` that had once stopped at a limit, the session left its login at once. It stays.
- A conversation that you picked in Claude Code's own list ran without `max` and Ultra. It gets them back.
- If somebody had used `/fast` on a login, Claude Code could start the next session there in fast mode, which costs credits. Every session starts without it, and you turn it on in each one.
- After a restart of Vapor's service, “Sign in again…” opened a second sign-in. It goes back to the one that waits.
- While you spoke an answer, clicks on the keys in the last row didn't count. They count.
- What you type right behind spoken words stays in the prompt.
- News about a pull request reached a worker whose mission was paused or at its limit. It waits until the mission goes on.
- A mission with a limit started work before Vapor had counted what it used. It starts nothing until then. If nobody can count for two minutes, **Needs you** asks.
- The forecast made a client that takes over the work of others last too long. One forecast covers all of them.
- After `vapor update --rollback`, an open screen stayed on the newer version. It follows.
- If nobody gets an answer from Vapor's service for a minute, it starts again by itself.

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
