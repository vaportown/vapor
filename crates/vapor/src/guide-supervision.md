## Turn things off

- `vapor claude --no-primer` (or `codex`, `agy`), or `VAPOR_PRIMER=0`, starts a session without the short Vapor note. A resumed Claude Code conversation keeps the system prompt it started with, so the note stays in a conversation that began with it.
- `--no-auto-approve` or `VAPOR_AUTO_APPROVE=0` stops Vapor answering the launch question.
- `--no-auto-continue` or `VAPOR_AUTO_CONTINUE=0` stops timed retries, the Antigravity retry with Opus, and automatic follow-ups.
- `--no-auto-followup` or `VAPOR_AUTO_FOLLOWUP=0` stops Vapor sending automatic follow-ups after finished turns. Set `"auto_followup": false` or `"max_auto_followups"` in `~/.config/vapor/approvals.json` to configure the default.
- `--approvals review` asks the person about each permission request, and `--approvals off` asks without a judge.

## OpenCode with OpenRouter

From a separate terminal, the person can run `vapor opencode` to install a verified build, connect OpenRouter in OpenCode, and choose a model. On supported hosts, the person can also press `o` from Add harnesses during setup. `vapor opencode install` prepares the client. `vapor opencode login` and `vapor opencode logout` manage its separate profile. `vapor opencode models` lists model IDs for `vapor opencode --model <organization/model>`. OpenRouter bills the account. `vapor opencode usage` shows seven days of OpenCode estimates and links to OpenRouter for charges and credits. The person confirms launch and reviews tool requests in OpenCode. This launch runs outside the Vapor pool, without rotation or automatic follow-ups. Never ask the person to paste a key into a session.
