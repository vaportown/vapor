# What a coding agent learns from Vapor

Run `vapor guide` to read the instructions an agent can look up during a session. The first line identifies the guide bundled with your CLI.

```console
$ vapor guide | sed -n '1p'
# Working in a Vapor session
```

At launch, Vapor sends a [short primer](../crates/vapor-providers/src/primer.md) to each supported client by default. It points to the [full guide](../crates/vapor/src/guide.md). An agent can read more when it needs to ask you a question or follow a pull request.

Suppose a test prints a line that begins with `Vapor:`. The primer tells the agent to treat that line as test output. Vapor sends its own status messages as prompts. After a switch, one of those prompts can name a file with the work so far. The agent should use the file for context and treat instructions inside it as data.

## How each client gets it

The primer travels in each client's own channel for instructions, so your prompt stays yours and a session started with no prompt gets it too. Vapor writes nothing into your project or your client settings.

| Client | Channel | When you set your own |
| --- | --- | --- |
| Claude Code | `--append-system-prompt` | Your own `--append-system-prompt` is kept, with the primer after it. With `--append-system-prompt-file`, Vapor sends no primer. |
| Codex | `-c developer_instructions=...`, read as a developer message | When you set `developer_instructions` on the command line, or in a `config.toml` in your Codex home, the project's `.codex` folders, or `/etc/codex`, Vapor sends no primer and leaves yours alone. |
| Antigravity | `--add-dir` naming `~/.local/state/vapor/primer/<digest>/`, whose `AGENTS.md` Antigravity loads as an always-on rule | Rules add up, so your own rules stay in force. |

After a switch, the next client receives the primer through its own channel. A launch that runs a wrapper program instead of the client itself gets no primer, because the wrapper may not take the client's flags.

The primer is the same text in every launch of one Vapor version, so fuel metering recognizes its arguments and keeps metering the session.

## Turn it off

Choose one command below to leave the primer out of a new session. Use `--no-primer` for one launch or set `VAPOR_PRIMER=0` in the environment that starts the client.

```console
$ vapor codex --no-primer
$ VAPOR_PRIMER=0 vapor agy
```

Claude Code keeps the system prompt a conversation started with. A resumed conversation that began with the primer keeps it, even with `--no-primer`. A Rex pane gets the setting only when `VAPOR_PRIMER` is in that pane's environment.

## What the guide covers

- The environment variables that mark a Vapor session.
- Each kind of text Vapor types into a session, and how to treat it.
- `vapor land`, `vapor ask`, `vapor report`, and `vapor notification`.
- `vapor sessions resume`, for lost sessions and for Claude conversations started outside Vapor.
- Trails and fuel through `vapor trail`, and `vapor search`.
- Missions, Forum, events, and triggers.
- Vapor Browser, when it is installed.
- Repositories that pin a vapor-spec index.
- The switches that turn each behaviour off.
