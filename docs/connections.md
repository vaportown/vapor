# Use an API key or cloud account alongside subscriptions

Use a connection for a work project and keep your subscription for personal sessions. You can also use a connection as your only way to start Codex, Claude Code, or Antigravity.

From your project folder, check which commands your copy of Vapor supports.

```sh
vapor connections --help
```

- If the command is missing, [build from source](../README.md#build-from-source). Replace `vapor` below with the full path to your build’s `target/debug/vapor`. The screen needs the matching service.
- If help only lists setup with flags, [add a connection with flags](#add-a-connection-with-flags) and check folder paths with `vapor connections list` in place of `vapor connections here`.
- If help omits `default` and `forget`, use the source build for per-client defaults, `--subscription`, and version 2 settings.

## Choose how to start

A **login** is a subscription on this computer. A **connection** is a name for one client, model, and payer label. Saving a connection leaves your logins and folder settings alone.

Check what a new session would use in this folder. This command works offline and starts nothing.

```sh
vapor connections here
```

If the folder requires a connection, use the command it shows. A folder rule blocks subscriptions, other connections, and other clients. Otherwise, check the client you want. For example, Codex can have a work default while Claude Code uses a login.

| In a folder without a rule | What Vapor does |
| --- | --- |
| `vapor codex` | Uses your administrator’s Codex default, then yours if the administrator set none. Without a default, it uses a login if allowed. |
| `vapor codex --connection work` | Uses the saved Codex connection for one session. |
| `vapor codex --subscription` | Uses a subscription login for one session if allowed. |

Use one flag per start. Neither flag changes a default. If your administrator requires connections and there’s no default, choose an approved name even if you see only one. If there’s none for your client, ask your administrator.

At a limit, Vapor can switch subscription logins or wait. It never switches a subscription session to a connection or moves a connection session to another payer. Your provider or gateway controls charges and access. Changing the credential behind a name can change who pays without changing the label.

## Set up one connection

Install the coding client you’ll use. You can start a connection from your terminal without Rex. In your own terminal, check for a name you can reuse.

```sh
vapor connections list
```

If your client has a connection, [inspect it before starting](#check-and-start-one-session). Use its name in place of `work` below. Check that the client, source, and payer label match what you intended. If your administrator manages the list, ask them which credentials to supply or how to get a missing connection.

For a new name, run guided setup.

```sh
vapor connections add
```

1. Choose the client and how you connect. For this example, choose Codex with an OpenAI API key.
2. Give the connection a short name, such as `work`.
3. Enter a model ID your provider offers, such as `gpt-5`.
4. Enter a payer label you’ll recognize in the picker, such as `Work`.
5. For a key, enter the environment variable name `WORK_API_KEY`. Keep its value in your credential manager. For a cloud account, use the profile or project your team supplies.
6. Review the choice. Type `y` to save, or leave any line blank to cancel.

Setup runs offline. It doesn’t test the credential, check a balance, or change your client’s sign-in. Give another key, project, or model its own name so you can choose between them.

## Check and start one session

Inspect the saved model and payer label before spending anything.

```sh
vapor connections show work
```

These next steps apply to the Codex example above. Look for `codex-api`, `gpt-5`, and the payer label `Work`. Make `WORK_API_KEY` available to the terminal through your credential manager. Only start the client if you’re ready for the provider to charge for usage.

```sh
vapor codex --connection work
```

That command runs in this terminal. You can add one quoted prompt. The connection supplies the model and provider, so leave off native client flags.

On the Vapor screen, press Tab and use the arrow keys to choose the connection. Check the folder, model, and payer label.

- Press Enter or Tab to keep that choice, or Esc to restore your previous one. The draft stays in the prompt.
- With the picker closed, press Enter to start the session on the displayed choice.

The Rex pane that starts the client needs access to the variable. A variable set only in another terminal might not reach it.

## Remember a connection for one client

You can save a default with a personal list. With a managed list, you need version 2 and a client without a team default. Otherwise, choose an approved connection for one session with `--connection NAME`.

Suppose you use `work` for Codex across projects. In your terminal, save it once and check the result.

```sh
vapor connections default work
vapor connections here
```

Check the model and payer label. In a folder without a rule, `vapor codex` starts on `work`. If you include a prompt and Vapor picks a default, it asks before sending. Other clients and running sessions keep their choices.

On Home, press F4 and open **New sessions**. Choose Codex, then `work`. Check the model and payer label and confirm. You can also press Tab in a folder without a rule, highlight the connection, and press Ctrl+S. Esc cancels the change. Saving never sends your draft.

Before sending a prompt from Home, use Tab to choose the connection or a subscription model. To switch back to a subscription for future starts, [choose its model](settings.md#pick-a-default-model-for-each-client) and confirm. Editing the subscription model in `config.toml` leaves `work` in place. If an administrator sets the client’s default, you can choose another approved connection for one session.

For a personal session, run `vapor codex --subscription` where subscriptions are allowed. To remove your preference across projects, run this instead.

```sh
vapor connections forget codex
```

Use `claude` for Claude Code or `agy` for Antigravity. Forgetting a preference keeps the connection, folder rules, and any administrator default.

## Require a connection for a project

Suppose you want every new session under your work project to use `work`. From the project root, run this once.

```sh
vapor connections bind work
```

In the project or a subfolder, run `vapor connections here` again. It names `work` and shows `vapor codex` as the start command. If you try `vapor claude` there, Vapor stops before starting Claude Code. A closer folder rule takes precedence.

To undo the rule, return to the folder where you set it.

```sh
vapor connections unbind
vapor connections here
```

Check the second result for a parent rule or client default. Unbind a personal project before moving it and bind it again afterward. To delete `work`, forget any default that uses it and unbind each folder that requires it. Then run `vapor connections remove work`. The client files stay on disk.

## Add a connection with flags

These commands are alternatives to guided setup. Replace the example model IDs with ones your organization enables. Supply only the variable name. None of these commands starts a session.

### Codex

For [OpenAI API access](https://developers.openai.com/codex/auth/), use a dedicated variable. Start with `vapor codex --connection work`.

```sh
vapor connections add work --source codex-api --model gpt-5 --payer Work \
  --credential-env WORK_API_KEY
```

### Claude Code

For an [Anthropic API key](https://code.claude.com/docs/en/authentication), use `claude-api`. Start with `vapor claude --connection team`.

```sh
vapor connections add team --source claude-api --model claude-sonnet-4-5 --payer Work \
  --credential-env CLAUDE_WORK_KEY
```

### Antigravity

For a [Gemini API key](https://antigravity.google/docs/gemini-api/), use `agy-gemini`. Start with `vapor agy --connection lab`.

```sh
vapor connections add lab --source agy-gemini --model gemini-2.5-pro --payer Work \
  --credential-env GEMINI_WORK_KEY
```

### Gateways and cloud accounts

Keep the name, `--model`, and `--payer`. Replace the source and credential options with the ones in your row. For a gateway, use a base URL without embedded credentials.

| Client | `--source` | Other options |
| --- | --- | --- |
| Codex with a Responses gateway | `codex-provider` | `--provider NAME --endpoint URL --credential-env NAME` |
| Claude Code with a Messages gateway that accepts `x-api-key` | `claude-gateway` | `--endpoint URL --credential-env NAME` |
| Claude Code with Amazon Bedrock | `bedrock` | `--cloud-profile NAME --location REGION` |
| Claude Code with Vertex AI | `vertex` | `--project ID --location REGION` |
| Claude Code with Microsoft Foundry | `foundry` | `--project RESOURCE --credential-env NAME` |
| Antigravity with Google Cloud | `agy-adc` | `--project ID --location global` (or `us` or `eu`) |

Vertex AI and Antigravity use Application Default Credentials (ADC). To select a credentials file, add `--credential-env NAME` and set that variable to the file’s absolute path. [Antigravity uses the quota project in that file](https://antigravity.google/docs/business/authentication/) ahead of `--project`.

[OpenCode](opencode.md) has separate setup for Ollama and OpenRouter.

## Ask your agent

An agent in a subscription session can check the choice offline. Give it this request.

```text
Run vapor connections here --json in the project. Check clients.codex.route and tell me what a new Codex session would use. For a connection, include the model and payer label. If I need to choose, show my options from vapor connections list --json. Leave the start to me. Don’t read credentials or change settings.
```

A null top-level `connection` means there’s no folder rule. Check `clients.codex`, `clients.claude`, `clients.agy`, or `clients.grok` for each client’s decision. Grok Build uses a subscription. A folder rule that requires a connection can block it. For a login, check `subscription.preferred_model`, `subscription.available_model`, and `subscription.reason`. An agent can see a saved preference with `unverified` when it has no access to the person’s list of available models. These results describe new starts. They can’t tell you who pays for a running session.

An agent running inside a connection can read `vapor guide` but has no Vapor session access. Run the inspection commands in your own terminal. Only you can set up a connection, change a preference, or start a connection session.

## Troubleshoot a start or return

| What happened | What to check |
| --- | --- |
| Vapor asks you to set a variable | Supply it to the terminal that starts the client. Check the variable name with your administrator. Keep its value out of chat and shell history. |
| A different client or connection is required | Run `vapor connections here` in the target folder. A parent may have set the rule. |
| Your default changed or disappeared | Inspect the name with `vapor connections show work` if it’s listed. Save your choice again or run `vapor connections forget codex`. Vapor stops before using a different payer. |
| The client asks for setup again | Each session gets its own client folder under `~/.config/vapor/connections/`. Your subscription profile stays separate. |
| The provider refuses a request | Check access, model availability, and billing with the provider. You decide whether to retry. The client or gateway may retry on its own. |
| A session won’t reopen | Vapor needs the same settings, project folder, and saved conversation. Restore the original settings or start a new session yourself. Vapor never repeats the first prompt on your behalf. |

You handle approvals on a connection. Vapor skips automatic summaries and retries. Missions use subscription logins.

## Configure a managed computer

Give everyone on a computer the same list and pick a default for each client that needs one. This example requires connections and works in every clone without any folder setup.

Use your device management system to install `/etc/vapor/connections.json`. Keep the file and its parent directory owned by root and writable only by root. Distribute names and settings only. Each person supplies credentials separately.

```json
{
  "version": 2,
  "connections_only": true,
  "connections": [
    {"id": "dev", "source": "codex-api", "model": "gpt-5", "payer": "Work", "credential_env": "WORK_API_KEY"},
    {"id": "ops", "source": "claude-api", "model": "claude-sonnet-4-5", "payer": "Team", "credential_env": "CLAUDE_WORK_KEY"}
  ],
  "defaults": {"codex": "dev", "claude": "ops"}
}
```

Run `vapor connections here` in a project. Check that `vapor codex` would use `dev` and `vapor claude` would use `ops`. The command `vapor agy` stops because there’s no approved Antigravity connection. If you omit `defaults`, each person can use `vapor codex --connection dev` once or save `dev` with `vapor connections default dev`.

- Include at least one connection. Set `connections_only` to `true` to block subscription starts or `false` to allow them outside required folders. Omitting this setting makes a version 2 managed file invalid.
- Use any subset of `codex`, `claude`, and `agy` in `defaults`, or omit `defaults`. Each value must name a listed connection for that client. Omit a client to let each person remember a choice. Vapor never picks a default by counting connections.
- To require `dev` in one project, add `"projects": [{"path": "/srv/payments", "connection": "dev"}]` beside `defaults`. Use the absolute, resolved path on that computer. In this folder and its subfolders, even `vapor claude` stops. A closer rule wins.

### What happens to other work

With `connections_only` set to `true`, Vapor starts only approved connections. New subscription sessions, missions, and OpenCode starts (including local models) are unavailable. Vapor won’t start automatic model work with a login. Running sessions stay open for you to finish. You can read history and check a dispatch receipt.

If an approved connection is missing or the file is invalid, run `vapor connections here` and ask your administrator to fix the list. Vapor never sends your prompt through a login to recover from a connection error.

### Upgrade a managed computer

Upgrade the CLI and service together before distributing a version 2 file. Check for `default` in `vapor connections --help`. Earlier clients that support only version 1 reject version 2. Clients that predate connections can ignore the file.

A version 1 managed file keeps its list and folder rules. To allow personal choices alongside subscriptions, change `version` to `2`, add `"connections_only": false`, and omit `defaults`. Replace the file in one step. Removing it exposes the personal list and folder rules again.

The managed file replaces `~/.config/vapor/connections.json` while present. When you choose a default from a managed list, Vapor saves your preference in `~/.config/vapor/managed-defaults.json`. The shared list stays unchanged. On an unmanaged computer, remembering a default upgrades the personal file to version 2.

These rules cover starts through Vapor. Native clients and their tools can access local files and may inherit credentials. Enforce access and spending limits at your provider or gateway.
