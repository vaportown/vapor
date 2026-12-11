# Agents in a Vapor session

Every session Vapor starts gives its agent the primer: about a hundred words on working in a Vapor session, ending with a pointer to `vapor guide`.

The agent learns that Vapor can switch the session to another harness, how to tell a `Vapor:` status message from text that only looks like one, how to hand a pull request to `vapor land`, and how to ask you a question. `vapor guide` prints the full reference, and the agent reads it when it needs more.

```console
$ vapor claude
$ vapor guide | head -3
# Working in a Vapor session

Vapor started this session. It wraps the harness you run in, keeps your work going across usage limits, and gives you commands to reach the person and the rest of Vapor.
```

## How each client gets it

The primer travels in each client's own channel for instructions, so your prompt stays yours and a session started with no prompt gets it too. Vapor writes nothing into your project or your client settings.

| Client | Channel | When you set your own |
| --- | --- | --- |
| Claude Code | `--append-system-prompt` | Your own `--append-system-prompt` is kept, with the primer after it. With `--append-system-prompt-file`, Vapor sends no primer. |
| Codex | `-c developer_instructions=...`, read as a developer message | When you set `developer_instructions` on the command line, or in a `config.toml` in your Codex home, the project's `.codex` folders, or `/etc/codex`, Vapor sends no primer and leaves yours alone. |
| Antigravity | `--add-dir` naming `~/.local/state/vapor/primer/<digest>/`, whose `AGENTS.md` Antigravity loads as an always-on rule | Rules add up, so your own rules stay in force. |

The client after a switch gets the primer the same way. A launch that runs a wrapper program instead of the client itself gets no primer, because the wrapper may not take the client's flags.

The primer is the same text in every launch of one Vapor version, so fuel metering recognizes its arguments and keeps metering the session.

## Turn it off

Start a session with `--no-primer`, or set `VAPOR_PRIMER=0`:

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
