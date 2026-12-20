## Turn things off

- `vapor claude --no-primer` (or `codex`, `agy`), or `VAPOR_PRIMER=0`, starts a session without the short Vapor note. A resumed Claude Code conversation keeps the system prompt it started with, so the note stays in a conversation that began with it.
- `--no-auto-approve` or `VAPOR_AUTO_APPROVE=0` stops Vapor answering the launch question.
- `--no-auto-continue` or `VAPOR_AUTO_CONTINUE=0` stops timed retries, the Antigravity retry with Opus, and automatic follow-ups.
- `--no-auto-followup` or `VAPOR_AUTO_FOLLOWUP=0` stops Vapor sending automatic follow-ups after finished turns. Set `"auto_followup": false` or `"max_auto_followups"` in `~/.config/vapor/approvals.json` to configure the default.
- `--approvals review` asks the person about each permission request, and `--approvals off` asks without a judge.

## OpenCode with open models

Run `vapor opencode status --json` to check setup before opening a window. It reports the verified installation, saved sign-in, and three default models. A saved sign-in can expire. This check leaves the password store closed and omits balances, identifiers, and allowance amounts.

When the person asks for OpenRouter, run `vapor opencode setup`. Vapor prepares OpenCode and requests a separate terminal for sign-in if needed. The person chooses a weekly limit in the terminal and approves sign-in in their browser. Check status again. An open window does not confirm sign-in. Use `vapor opencode setup login` to reconnect on request. From the project folder, `vapor opencode setup auto` opens the preview and `vapor opencode setup local` opens the Ollama picker. Use `vapor opencode setup credits` only when the person asks to add funds. Leave payment and session starts to them. Without a desktop, give them the command Vapor prints.

From a separate terminal, the person can run `vapor opencode` to choose OpenRouter or a local Ollama model. On a supported personal terminal, press `o` during setup or on the Pool screen to leave the workspace and open the chooser. `vapor opencode install` prepares the verified client. This launch runs outside the Vapor pool, without rotation or automatic follow-ups. The person reviews tool requests in OpenCode. Small or unknown local models and OpenRouter models outside the Auto list get read-only tools and up to two steps per turn. Other models get up to eight steps. Each OpenRouter step can incur a charge. `VAPOR_OPENCODE_CHILD` limits Vapor commands in a tool shell to bundled help, the guide, version information, and benchmark results. An approved shell command runs as the person.

Press `v` in the OpenRouter chooser to compare published Terminal-Bench runs. Use `vapor opencode benchmarks --json` from an agent session, before sign-in if needed. The snapshot records the test version, agent, effort, and source. Its scores describe the named test runs.

At the person’s request, `vapor opencode setup auto --min-terminal-score 57` opens Auto with a minimum published score of 57%. Only measured revisions that meet the minimum and fit the available funds can enter the session. The person reviews the selection before starting. In a personal terminal, run `vapor opencode --min-terminal-score 57` for the same preview.

Use `vapor opencode login` to connect OpenRouter in a browser. Vapor saves the connection in Keychain on macOS or Secret Service on Linux with `secret-tool`. `vapor opencode logout` disconnects this computer. Never ask for a password or key. OpenRouter bills the person for requests. If they linked provider keys to OpenRouter, those providers can also bill them directly. Vapor counts both costs as reported by OpenRouter. Prompts and code can reach OpenRouter and its model hosts.

Use `vapor opencode --auto` to route each request within the available defaults. Auto prefers Mistral 5 Flash for routine work, DeepSeek V4.1 Flash 1214 for complex work, and Kimi K3.1 Pro for writing. All three are in Light. Use `vapor opencode --choice light` to require that tier. An empty tier stops before sign-in. Run `vapor opencode models` for available defaults or `vapor opencode --model <organization/model>` to pin an eligible ID. Use `vapor opencode --local` to choose installed Ollama weights. A local session never falls back to OpenRouter.

Use `vapor opencode credits` to fund OpenRouter in a private window. Check the sign-in before paying. `vapor opencode usage` refreshes the balance when available, this connection’s weekly spending, and pending receipts. `vapor opencode budget 5` sets a five-dollar allowance on this computer, resetting Monday at 00:00 UTC. Use `vapor opencode budget off` to remove it. Vapor rechecks model revisions, prices, and funds before reserving an estimate for each request. The final charge can exceed it. After an interruption, check usage before using `vapor opencode resolve` to count the full reservation toward the week the request began.
