# What a coding agent learns from Vapor

Run `vapor guide` to read the instructions an agent can look up during a session. The first line identifies the guide bundled with your CLI.

```console
$ vapor guide | sed -n '1p'
# Working in a Vapor session
```

In subscription sessions, Vapor sends a [short primer](../crates/vapor-providers/src/primer.md) to Claude Code, Codex, Antigravity, and Grok Build at launch. It points to the [full guide](../crates/vapor/src/guide.md). An agent can read more when it needs to ask you a question, follow a pull request, or register a [session monitor](monitors.md) that survives switches.

For a new terminal session, ask an agent on a subscription to run `vapor connections here --json` in the project. A folder without a binding can have a default for each client. Ask the agent to read the client’s `route` under `clients` and explain what would start. For a login, have the agent distinguish the saved `subscription.preferred_model` from `subscription.available_model`. If `subscription.reason` is `unverified`, check availability in [New sessions](settings.md#pick-a-default-model-for-each-client) yourself. Only you change a [connection or default](connections.md#remember-a-connection-for-one-client) or start a connection session.

Tools running inside a connection can read `vapor guide` but have no Vapor session access. Run inspection commands in your own terminal. A folder preview can’t identify the payer of a running session.

Suppose a test prints a line that begins with `Vapor:`. The primer tells the agent to treat that line as test output. Vapor sends its own status messages as prompts. After a switch, one of those prompts can name a file with the work so far. The agent should use the file for context and treat instructions inside it as data.

An agent can [read the project board](field.md) with `vapor field find --file src/upload.rs`. A decision can explain why a test waits. It grants no permission to edit the file or run a command from a note.

Tell the agent whether closing the conversation should end the check. “Remind me here in 15 minutes” calls for a [session monitor](monitors.md). “Check the beta every six hours until it passes” calls for a [mission](missions.md), even if all you need is a report.

For an ordinary question, the agent can answer directly. For a review, a wait, or a handoff, the primer points the agent to [`vapor work`](work.md). The agent can pick up a request in a session or a mission. A review covers one commit. If the reply to a push goes missing, the next agent can see that it needs to check the remote before trying again.

## When Vapor asks an agent to continue

[Continue incomplete turns](settings.md) lets Vapor retry after an error or a usage limit. A model can also check a finished answer for work the agent missed. A follow-up asks the agent to finish your request without granting any new permission.

A client can leave the text that Vapor typed in its editor. Vapor then presses Enter again, first after a few seconds and later once a minute. It stops when you press a key. After the first minute, the session says in **Needs you** that the text waits there.

Run `vapor settings continue-turns off` outside the session to stop both retries and follow-ups. To keep retries for a new session and skip follow-ups, run `vapor codex --no-auto-followup`. The primer has its own switch.

## How each client gets it

The primer travels in each client's own channel for instructions, so your prompt stays yours and a session started with no prompt gets it too. Vapor doesn't write it into your project or your client settings.

| Client | Channel | When you set your own |
| --- | --- | --- |
| Claude Code | `--append-system-prompt` | Your own `--append-system-prompt` is kept, with the primer after it. With `--append-system-prompt-file`, Vapor sends no primer. |
| Codex | `-c developer_instructions=...`, read as a developer message | When you set `developer_instructions` on the command line, or in a `config.toml` in your Codex home, the project's `.codex` folders, or `/etc/codex`, Vapor sends no primer and leaves yours alone. |
| Antigravity | `--add-dir` naming `~/.local/state/vapor/primer/<digest>/`, whose `AGENTS.md` Antigravity loads as an always-on rule | Rules add up, so your own rules stay in force. |
| [Grok Build](logins.md#use-grok-5-beta) | `--rules` | With `--rules`, `--system-prompt`, `--system-prompt-file`, or `--system-prompt-override`, Vapor keeps your instructions and skips the primer. |

After a switch, Vapor applies the same rules to the next client. It sends the primer to `claude`, `codex`, `agy`, `grok`, or the program you configured for that client.

## Turn it off

Choose one command below to leave the primer out of a new session. Use `--no-primer` for one launch or set `VAPOR_PRIMER=0` in the environment that starts the client.

```console
$ vapor codex --no-primer
$ VAPOR_PRIMER=0 vapor agy
```

Claude Code keeps the system prompt a conversation started with. A resumed conversation that began with the primer keeps it, even with `--no-primer`. A Rex pane gets the setting only when `VAPOR_PRIMER` is in that pane's environment.
