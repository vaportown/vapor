# Which instructions follow you when you switch logins?

You add a second Codex login. Should it use the first login’s `AGENTS.md`? Run this in your terminal to see which files and tools differ.

```sh
vapor doctor
```

These instructions cover subscription logins. To use an API key or cloud profile alongside them, [add a connection](connections.md). Each connection session gets its own client folder.

Choose a [model for each client](settings.md#pick-a-default-model-for-each-client) in **New sessions**. Check `vapor connections here` before starting a client. If Codex has a [connection default](connections.md#remember-a-connection-for-one-client), use `vapor codex --subscription` for one session on a login. A folder rule or an administrator can require a connection and block subscription starts.

A Claude Code or Codex login you add normally shares the files of another login of the same client. The source folder is usually `~/.codex` or `~/.claude`. A login you used before setting up Vapor may have its own files. For example, you might see this for Claude Code.

```text
⚠ claude:work has its own CLAUDE.md and 2 skills. A session that moves there works by other rules.
  Open claude:work under Usage in Vapor, and choose Share or Keep separate.
```

For Claude Code and Codex, the source build groups logins that point to the same instruction file. Two independent copies can contain the same words. Editing one leaves the other alone. For Codex, check for a nonempty `AGENTS.override.md` before editing `AGENTS.md`. The grouping uses file identity and size. It can count a file of spaces as an override.

| What you want | What to choose |
| --- | --- |
| Use the same client files and tools on both logins | **Use them** in Needs you or **Share…** under Usage |
| Keep this login’s files, shared preferences, and automatic switches | **Keep** when asked |
| Keep this login’s files and turn off shared preferences and automatic switches | [**Keep separate…** under Usage](#keep-a-work-login-separate) |
| Share one preference across different clients | [Review the audience for guidance](#share-a-preference-across-clients) |

## Use Grok Build

Run `vapor grok` to start the newest supported release on your login. [The 0.8.28 release](https://github.com/vaportown/vapor/releases/tag/v0.8.28) requires Grok 5 Beta. To use Grok 4.7, [build the CLI and service from the same source](../README.md#build-from-source).

```sh
grok --version
vapor harness login grok
vapor harness status
```

Look for `grok 2.` and `[unified]` in the version line. If you use the original Grok CLI or Cursor’s `agent` CLI, follow the [Grok Build update instructions](https://docs.grok.com/build/whats-new).

Run the login command in your own terminal. Choose **Sign in with Grok Build** for a Cursor account or work SSO. Choose **Sign in with Grok** for a Grok account. A unified account can use either. Both routes can open a Cursor page.

Choose **Grok** in Home or run `vapor grok --effort high`. Vapor checks the [model list and usage](https://docs.grok.com/build/cli/reference) for the same login before sending a prompt.

| Releases the login lists | What starts | Effort choices |
| --- | --- | --- |
| [Grok 5 Beta](https://docs.grok.com/build/agents-window/models/grok-5-beta), with or without 4.7 | `grok-5-beta` | `low`, `medium`, `high`, or `max` |
| [Grok 4.7](https://docs.grok.com/build/agents-window/help/models-and-usage/grok-4-7) without 5 Beta | `grok-4.7` | `low`, `medium`, `high`, or `xhigh`. Plus and Start use `medium`. |
| Neither | No session starts | Run `grok models` for the login you use in your terminal. |

Leave out `--effort` to use the client’s default. To require one release, run `vapor grok --model grok-4.7` or `vapor grok --model grok-5-beta`. If that release is missing, Vapor stops before sending the prompt.

The source build requires room in your weekly or monthly allowance. In [Grok billing](https://grok.com/dashboard/billing), turn off additional usage or set a [monthly limit](https://docs.grok.com/x-subscription/spending-caps) of $1 or less. The 0.8.28 release requires additional usage off.

A request can run past the included allowance and [use paid credit](https://docs.grok.com/x-subscription/prepaid-balance). Turning off Auto Top-up leaves any prepaid balance available. The monthly limit caps additional usage. It doesn't cap purchases of credit.

After a billing change, choose **Read again** on the Grok login under **Usage**. With the source build, you or your agent can also run this command.

```sh
vapor harness refresh grok
```

A login can show `100% left` and `$0.00 of $1.00 this month`. The first number shows included usage left. The dollar amounts show paid usage and its cap. Vapor checks the total cap, even if a larger one has less than $1 left. A missing or unverifiable cap blocks a start unless Grok reports additional usage off.

Use `vapor harness status` for the saved readings. A refresh can report a blocked login. If it can't read a login, it leaves the old allowance out of the reply.

If your profile defines [custom models or request headers](https://docs.grok.com/build/settings/reference), keep those settings in a separate Grok profile. A custom model can use the same ID as a subscription model. Vapor checks the profile before it starts a session.

To use a second subscription, run `vapor harness login grok` again. Each login has its own `GROK_HOME`. Vapor turns off API-key sign-in for the Grok processes it starts. Reopen a saved conversation with the original login in its project folder. At a limit, a different login starts a new conversation with a handoff.

Where you set a restriction matters at a limit.

- With a sandbox, tool limit, or custom rule on the command line, Vapor can start another Grok login with the same options. It leaves other clients out of the switch.
- With a [sandbox or tool rules in the login’s configuration](https://docs.grok.com/build/settings/reference), Vapor waits for that login. It also waits when a project sets Grok permissions or Vapor can’t read the settings.
- When Vapor can’t save the restrictions, it skips unattended recovery. Reopening from Home starts Grok in plan mode with automatic actions off. To keep command-line restrictions, pass them again when you resume from the terminal.

After you run `/new` or `/clear`, send a request in the new tab. Vapor waits for Grok to save it before offering that conversation for recovery.

**Ask your agent** “Refresh Grok in Vapor. Tell me which model I can use, how much is left, and what the monthly cap is. Leave billing and sign-in to me.”

## Keep two Antigravity logins ready

With a CLI and service built from the same [source](../README.md), check the client version and find the login marked **standby**.

```sh
agy --version
vapor harness ls
```

With Antigravity 1.6.7, run this in your own terminal. Replace `agy:work` with the standby ID. To add a new account, use `agy` in its place.

```sh
vapor harness login agy:work --private --default
```

Antigravity asks you to sign in once. It stores this sign-in in a file under `~/.config/vapor/profiles/agy/` in a folder only your user can open. The session uses that folder as its home, with its own settings and conversation history. Your shared login stays signed in, and any sessions using it keep running. An unrecognized client version or a different address stops the private launch.

When several logins have room for the same model release and effort, new Antigravity sessions try your default first. To choose a different ready login, run `vapor harness login <id> --default`. A login you pick for one session takes precedence. Without a private folder, logins take turns using the shared sign-in.

If you renew a private login with the wrong account, run the sign-in command again. Vapor asks you to type the address to sign out of that private folder. Press Enter without typing it to cancel.

A conversation stays in the folder where it began. `--continue` opens the latest conversation for the login you start. Removing a private login from Vapor leaves its sign-in and conversation files on disk.

**Ask your agent** “Run `vapor harness ls` and tell me which Antigravity logins are ready and which one is the default.”

## Share a preference across clients

Suppose you want every agent on this project to report which checks it skipped. You can share that sentence without linking client files or changing anyone else’s checkout.

Use a CLI and daemon built from the same [source](../README.md). Check your CLI for `--for LOGIN` first.

```sh
vapor guidance --help
```

If the command is unknown, keep using your client’s instructions. Earlier builds with guidance can include separate logins. With a matching build, run these commands from your own terminal in the project folder. Replace `codex:work` with an ID from the list.

```sh
vapor guidance
vapor harness ls
vapor guidance --for codex:work
```

**Who can read it?** Each selected client includes its current and future logins on this computer unless you keep them separate. A login that keeps its own files with **Keep** can read shared preferences. Keep private account details and credentials out.

**Keep separate** appears under **Usage** for Claude Code and Codex when there are files or logins to share. Antigravity logins with a private folder keep their own settings. To leave out an entire client, omit it from the topic’s client list. Use `claude,codex` to leave out Antigravity and Grok Build.

**Ask your agent** “Run `vapor guidance` and tell me which instructions you can read for this project. Leave my files and settings alone.”

Only you can change guidance, outside a session. For a new topic, use revision `0`. Choose the clients that should receive it.

```sh
vapor guidance set report.checks 0 claude,codex,agy "Report which checks ran and which you skipped."
```

```text
Shared instructions grant no permission.
Project · report.checks · revision 1 · claude,codex,antigravity · Report which checks ran and which you skipped.
```

A session reads guidance for its login and starting project. Linked Git worktrees share one project. Add `--global` to an edit to cover every project on this computer. Your own `vapor guidance` lists both revisions when a topic appears in both scopes. A session and its preview get one instruction per topic.

For example, suppose you share `report.checks` globally with those three clients, then set it for Codex in one project. Codex gets the project instruction there. Claude Code and Antigravity keep the global one. Revoking the project instruction brings the global one back for Codex.

To edit the topic, repeat `set` with the listed revision, the full client list, and the new text. If someone changed it, read again before editing. To withdraw the example at revision 1, run this command.

```sh
vapor guidance revoke report.checks 1
```

Revocation stops future reads of that revision. It cannot remove words from a conversation. Vapor asks the agent to read guidance at startup and after a switch. A custom Codex developer instruction or Claude Code system prompt file can prevent that reminder. A preview shows what a login can read. It cannot confirm the agent followed the instruction.

Keep team rules in the repository. Keep instructions you need when running a client directly in its own files. Guidance leaves those files, tool settings, and permission prompts alone.

## Share a login that has its own files

If a login lacks instructions or tools from the shared folder, Vapor looks for your previous choice. With [**Approve routine permissions**](settings.md) on, Vapor can start sharing automatically if you haven’t chosen. With it off, look in **Needs you** for a question about differing files. To revisit **Keep**, open the login under **Usage** and choose **Share…**.

Before changing the files, Vapor waits until no session runs on that login. Then it takes three steps.

1. It adds what Claude Code learned there about your projects to the first login. When a note has the same name and other text, Vapor keeps both. Claude Code reads only the first part of a long list of notes. If the two lists are too long together, the newer one comes first, and its first line leads to the other.
2. It moves the login's own files into the folder `before-sharing` beside them. It deletes nothing, and links that you made stay.
3. It links to the files of the first login. A permission rule that you add on one login counts on all of them.

To go back, open the login under **Usage** and choose **Keep separate…**. Automatic switches stop immediately. Vapor restores the login’s files and links after its sessions end. What Claude Code learned while the logins shared stays with the first one. When you remove a login from Vapor, it gets its own files back, too, once no session runs there. If Vapor restarts before that, do it by hand: delete the links in the login's folder, move back what is in `before-sharing`, and delete that folder, `project-servers`, and `.vapor-sharing`. If you delete the folder of the first login, the others have their own files again.

Claude Code deletes conversations after 30 days, or after the number of days in `cleanupPeriodDays`. A login that keeps them longer than the first one keeps its own `settings.json` and `hooks`. To share these too, write the higher number into the first login's `settings.json`.

To give linked logins a new rule or skill, add it to their shared folder. Check where a link points before editing it. In a session on another login, `claude mcp add` adds a server to that login only. To have the server everywhere, run the command in a terminal where `CLAUDE_CONFIG_DIR` isn't set.

## Keep a work login separate

Your employer may pay for one login and have its own rules for it. Open that login under **Usage** and choose **Keep separate…**. Vapor stops automatic switches and future [guidance](#share-a-preference-across-clients) reads for that login. It restores the login’s own files once its sessions end. Text in earlier conversations and files in the checkout stay where they are. **Share…** allows matching guidance again.

At a limit, Vapor can claim a free reset for its sessions. Otherwise they wait for that login. Only that login reviews their requests and writes their summaries. If it has no room, the requests wait for you.

Vapor starts a session there only if you ask for it, or if the client has no other login. Choose **New session** on the login's page, or name its folder in the terminal. This example needs an available login in a folder that allows subscriptions. If Claude Code has a connection default, add `--subscription` to the command.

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
| Antigravity | Settings and history for logins using the shared sign-in | A private login keeps its sign-in, settings, and conversations in its own folder |
| Grok Build | Preferences you send with `vapor guidance` | Sign-in, settings, and the conversation database |

A server that needs a sign-in asks for it once on each login.

A project's `CLAUDE.md` can import a file from outside the project. Claude Code asks once on each login whether it may read it. When a session moves, Vapor repeats the answer that you gave on the login before. With [**Approve routine permissions**](settings.md) off, the session moves only to logins where you answered the question.

A setting can belong to one login, such as an API key or another service. If either login has one in `settings.json` or `config.toml`, each keeps its own file, and `vapor doctor` names it. The same happens when the first login gets such a setting later. Write the permission rules that you need on both into both files.
