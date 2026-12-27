# Use an API key or cloud account alongside subscriptions

Use a connection for a work project and keep your subscription for personal sessions. You can also use a connection as your only way to start Codex, Claude Code, or Antigravity.

From your project folder, check which commands your copy of Vapor supports.

```sh
vapor connections --help
```

- If the command is missing, [build from source](../README.md#build-from-source). Replace `vapor` below with the full path to your build’s `target/debug/vapor`. The screen needs the matching service.
- If help only lists setup with flags, [add a connection with flags](#add-a-connection-with-flags) and check folder paths with `vapor connections list` in place of `vapor connections here`.

## Choose how to start

A **login** is a subscription on this computer. A **connection** is a name for one client, model, and payer label. Saving a connection leaves your logins and folder settings alone.

| In a folder without a rule | What Vapor does |
| --- | --- |
| `vapor codex` with a subscription login | Uses the usual login selection. At a limit, Vapor can switch logins or wait. |
| `vapor codex --connection work` | Opens one session on the saved Codex connection. Vapor never switches it to a login or another connection. |
| Tab at the Vapor prompt | Shows available choices. Check the connection name, model, and payer label before sending. |

Vapor never switches a subscription session to a saved connection. Your provider or gateway controls charges and access. Changing the credential behind a name can change who pays without changing the label.

Check whether this folder already requires a connection. This command works offline and starts nothing.

```sh
vapor connections here
```

If the result names a connection, use the command it shows. A folder rule blocks other clients and connections. If there’s no rule, choose how to start. This check describes new sessions. It doesn’t identify who pays for a running one.

## Set up one connection

Install the coding client you’ll use. You can start a connection from your terminal without Rex. In your own terminal, check for a name you can reuse.

```sh
vapor connections list
```

If `work` is listed, [inspect it before starting](#check-and-start-one-session). Check that the client, source, and payer label match what you intended. An administrator may use a different variable or a cloud profile. Ask which credentials to supply.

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

That command runs in this terminal. You can add one quoted prompt. The connection supplies the model and provider, so leave off native client flags. For your next session, omit `--connection work` in an unbound folder to use your usual login.

On the Vapor screen, press Tab and use the arrow keys to choose the connection. Check the folder, model, and payer label.

- Press Tab again to keep that choice without sending.
- Press Esc in the picker to restore your previous choice. The draft stays in the prompt.
- With a draft, Enter starts the session on the displayed choice.

The Rex pane that starts the client needs access to the variable. A variable set only in another terminal might not reach it.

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

Check the second result for a rule inherited from a parent. Unbind a personal project before moving it and bind it again afterward. To delete a name, unbind each folder that uses it and run `vapor connections remove work`. The client files stay on disk.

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
Run vapor connections here --json in the project. Tell me which client, model, and payer label it requires. If I can choose, run vapor connections list --json and show my options. Leave the start to me. Don’t read any credentials or change settings.
```

An agent running inside a connection can read `vapor guide` but has no Vapor session access. Run the inspection commands in your own terminal. Only you can set up, bind, remove, or start a connection.

## Troubleshoot a start or return

| What happened | What to check |
| --- | --- |
| Vapor asks you to set a variable | Supply it to the terminal that starts the client. Check the variable name with your administrator. Keep its value out of chat and shell history. |
| A different client or connection is required | Run `vapor connections here` in the target folder. A parent may have set the rule. |
| The client asks for setup again | Each session gets its own client folder under `~/.config/vapor/connections/`. Your subscription profile stays separate. |
| The provider refuses a request | Check access, model availability, and billing with the provider. You decide whether to retry. The client or gateway may retry on its own. |
| A session won’t reopen | Vapor needs the same settings, project folder, and saved conversation. Restore the original settings or start a new session yourself. Vapor never repeats the first prompt on your behalf. |

You handle approvals on a connection. Vapor skips automatic summaries and retries. Missions use subscription logins.

## Configure a managed computer

Personal settings live in `~/.config/vapor/connections.json`. A root-owned `/etc/vapor/connections.json` replaces the personal list on that machine. Keep the file and its parent directory owned by root and writable only by root. Distribute names and settings through your device management system. Each person supplies credentials separately.

```json
{
  "version": 1,
  "connections": [
    {"id": "work", "source": "codex-api", "model": "gpt-5", "payer": "Work", "credential_env": "WORK_API_KEY"}
  ],
  "projects": [
    {"path": "/srv/payments", "connection": "work"}
  ]
}
```

Use the absolute, resolved project path on that computer. Set `projects` to `[]` to leave the choice open. A folder rule applies to starts through Vapor. Native clients and their tools can access local files and may inherit credentials. Enforce access and spending limits at your provider or gateway.
