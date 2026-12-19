## Turn things off

- `vapor claude --no-primer` (or `codex`, `agy`), or `VAPOR_PRIMER=0`, starts a session without the short Vapor note. A resumed Claude Code conversation keeps the system prompt it started with, so the note stays in a conversation that began with it.
- `--no-auto-approve` or `VAPOR_AUTO_APPROVE=0` stops Vapor answering the launch question.
- `--no-auto-continue` or `VAPOR_AUTO_CONTINUE=0` stops timed retries, the Antigravity retry with Opus, and automatic follow-ups.
- `--no-auto-followup` or `VAPOR_AUTO_FOLLOWUP=0` stops Vapor sending automatic follow-ups after finished turns. Set `"auto_followup": false` or `"max_auto_followups"` in `~/.config/vapor/approvals.json` to configure the default.
- `--approvals review` asks the person about each permission request, and `--approvals off` asks without a judge.

## OpenCode with open models

From a separate terminal, the person can run `vapor opencode` to choose OpenRouter or a local Ollama model. On a supported personal terminal, press `o` during setup or on the Pool screen to leave the workspace and open the chooser. `vapor opencode install` prepares the verified client. This launch runs outside the Vapor pool, without rotation or automatic follow-ups. The person reviews tool requests in OpenCode. Small or unknown local models and OpenRouter models outside the Auto list get read-only tools and up to two steps per turn. Other models get up to eight steps. Each OpenRouter step can incur a charge. `VAPOR_OPENCODE_CHILD` limits Vapor commands in a tool shell to help, the guide, and version information. An approved shell command runs as the person.

Use `vapor opencode login` to connect OpenRouter in a browser. Vapor saves the connection in Keychain on macOS or Secret Service on Linux with `secret-tool`. `vapor opencode logout` disconnects this computer. Never ask for a password or key. OpenRouter bills the person for requests. If they linked provider keys to OpenRouter, those providers can also bill them directly. Vapor counts both costs as reported by OpenRouter. Prompts and code can reach OpenRouter and its model hosts.

Use `vapor opencode --auto` to match each request to an eligible open-weight model. To pin one, run `vapor opencode models`, then `vapor opencode --model <organization/model>`. Use `vapor opencode --local` to choose installed Ollama weights. A local session never falls back to OpenRouter.

Use `vapor opencode credits` to fund OpenRouter in a private window. Check the sign-in before paying. `vapor opencode usage` refreshes the balance when available, this connection’s weekly spending, and pending receipts. `vapor opencode budget 5` sets a five-dollar allowance on this computer, resetting Monday at 00:00 UTC. Use `vapor opencode budget off` to remove it. Vapor rechecks model revisions, prices, and funds before reserving an estimate for each request. The final charge can exceed it. After an interruption, check usage before using `vapor opencode resolve` to count the full reservation toward the week the request began.
