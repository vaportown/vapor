# Use the same instructions on every login

When a session moves to another login at a usage limit, it keeps your instructions, permission rules, skills, and MCP servers. The logins that you add in Vapor use the files of your first one. That is `~/.claude` for Claude Code and `~/.codex` for Codex.

A login can also have files of its own, for example because you used it before you had Vapor. `vapor doctor` names what differs.

```text
⚠ claude:work has its own CLAUDE.md and 2 skills. A session that moves there works by other rules.
  Open claude:work under Usage in Vapor, and choose Share or Keep separate.
```

## Share a login that has its own files

Vapor asks under **Needs you** before it changes such a login. With **Keep**, the login keeps its files, and sessions move there as before. To change your mind later, open the login under **Usage** and choose **Share…**.

After **Use them** or **Share**, Vapor waits until no session runs on that login. Then it takes three steps:

1. It adds what Claude Code learned there about your projects to the first login. When a note has the same name and other text, Vapor keeps both. Claude Code reads only the first part of a long list of notes. If the two lists are too long together, the newer one comes first, and its first line leads to the other.
2. It moves the login's own files into the folder `before-sharing` beside them. It deletes nothing, and links that you made stay.
3. It links to the files of the first login. A permission rule that you add on one login counts on all of them.

To go back, open the login under **Usage** and choose **Keep separate…**. The login has its own files and links again, and no session moves there or away. What Claude Code learned while the logins shared stays with the first one. When you remove a login from Vapor, it gets its own files back, too, once no session runs there. If Vapor restarts before that, do it by hand: delete the links in the login's folder, move back what is in `before-sharing`, and delete that folder, `project-servers`, and `.vapor-sharing`. If you delete the folder of the first login, the others have their own files again.

Claude Code deletes conversations after 30 days, or after the number of days in `cleanupPeriodDays`. A login that keeps them longer than the first one keeps its own `settings.json` and `hooks`. To share these too, write the higher number into the first login's `settings.json`.

To give every login a new rule or skill, add it to the folder of the first one. In a session on another login, `claude mcp add` adds a server to that login only. To have the server everywhere, run the command in a terminal where `CLAUDE_CONFIG_DIR` isn't set.

## Keep a work login separate

Your employer may pay for one login and have its own rules for it. Open that login under **Usage** and choose **Keep separate…**. It gets its own files back, and no session moves there or away.

At a limit, Vapor can claim a free reset for its sessions. Otherwise they wait for that login. Only that login reviews their requests and writes their summaries. If it has no room, the requests wait for you.

Vapor starts a session there only if you ask for it, or if the client has no other login. Choose **New session** on the login's page, or name its folder in the terminal.

```sh
CLAUDE_CONFIG_DIR=~/.claude-work vapor claude
```

The session runs in the terminal where you type the command. For Codex, set `CODEX_HOME`. `vapor harness ls` shows the folder of each login and marks a separate one.

Both ways also start a session on a login that shows no limits. Each token can cost money there, so Vapor starts none by itself while another login of its client is signed in. Unlike a session on a separate login, this one can move to another login at a limit.

## What the logins share

| Client | Shared | Stays with each login |
| --- | --- | --- |
| Claude Code | `CLAUDE.md`, `settings.json`, `keybindings.json`, rules, skills, agents, commands, hooks, output styles, themes, workflows, plugins, MCP servers, and memory | Sign-ins, history, memory of subagents, and skills from claude.ai |
| Codex | `AGENTS.md`, `config.toml` with its MCP servers, profiles, rules, skills, agents, prompts, hooks, and plugins | Sign-ins, history, and memories |
| Antigravity | All of its files, because one login is active at a time | The sign-in |

A server that needs a sign-in asks for it once on each login.

A project's `CLAUDE.md` can import a file from outside the project. Claude Code asks once on each login whether it may read it. When a session moves, Vapor repeats the answer that you gave on the login before. With [**Approve routine permissions**](settings.md) off, the session moves only to logins where you answered the question.

A setting can belong to one login, such as an API key or another service. If either login has one in `settings.json` or `config.toml`, each keeps its own file, and `vapor doctor` names it. The same happens when the first login gets such a setting later. Write the permission rules that you need on both into both files.
