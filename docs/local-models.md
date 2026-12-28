# Run local open models with Ollama

Configure offline open-weight models in Ollama for OpenCode coding sessions, question hints, and zero-cost session summaries. Vapor checks host memory and free disk space, talks to Ollama on `127.0.0.1:11434`, and keeps prompts on your computer.

```sh
vapor local status
vapor local setup
```

`vapor local status` reports Ollama status, host memory, free disk space, the recommended model, and installed offline weights. Run `vapor local setup` outside an agent session to install or start Ollama and pull a model. Setup saves the tag in `~/.config/vapor/settings.json`, offers optional local features, and loads the weights into memory.

You can open the same guided flow from the Vapor screen. Press F4 for **Settings**, then press L for **Local models**.

## Curated models and hardware fit

Vapor checks physical memory and free space under `OLLAMA_MODELS` (or `~/.ollama/models`). It recommends the largest curated model that fits. Before pulling a curated model, Vapor checks for at least the download size plus 4 GiB of free disk space. For custom tags whose download size is unknown ahead of time, Vapor checks for at least 4 GiB of free disk space.

| Model tag | Name | Download size | Memory tier | Role |
| --- | --- | --- | --- | --- |
| `muse-glimmer-1.5:30b` | Muse Glimmer 1.5 (30B) | 19.2 GB | 32 GB RAM | Strongest local model for coding, question hints, and summaries. |
| `qwen3.5:9b` | Qwen 3.5 (9B) | 6.6 GB | 16 GB RAM | Compact local model for 16 GB machines. |
| `qwen3.5:4b` | Qwen 3.5 (4B) | 3.3 GB | 8 GB RAM | Small local model for 8 GB machines. |

Run `vapor local models` to compare curated models against your computer's memory and disk space alongside installed Ollama weights. Add `--json` for structured output.

## Set up from your terminal

1. Check Ollama and hardware fit with `vapor local status`.
2. Run `vapor local setup` to install or start Ollama, choose a curated or custom offline tag, and pull weights with live progress.
3. Confirm whether to turn on question hints and local summaries. Vapor then loads the saved model with a 30-minute keep-alive (`30m`).
4. For scripted setup without prompts, pass `--yes` with an explicit tag or accept the hardware recommendation.

```sh
vapor local setup --model qwen3.5:9b --yes
```

To run each step separately outside an agent session, use the individual subcommands.

```sh
vapor local pull qwen3.5:9b
vapor local use qwen3.5:9b --hints --summaries
vapor local warm
```

## What a saved local model powers

Saving a local model stores its tag under `local-model` in `~/.config/vapor/settings.json`.

- **OpenCode sessions.** Saving a local model adds it to the OpenCode `local` row in the Vapor prompt picker (`Tab` on Home). You can also start a session with `vapor opencode --local`. Verified `muse-glimmer-1.5:30b` and `muse-glimmer-1.5:latest` builds, and local models with at least 32 billion parameters, get supervised coding tools. Smaller models get read-only tools. See [Run OpenCode with Ollama or OpenRouter](opencode.md).
- **Local question hints (`question-hints`).** Turn on **Local question hints** with `vapor settings question-hints on`. Vapor sends one uncertain question line from a session preview to local Ollama so it can highlight the line under **Needs you**. The model cannot supply text or send an answer.
- **Local session summaries (`local-summaries`).** Turn on both **Summarize sessions** (`vapor settings summarize-sessions on`) and **Local session summaries** (`vapor settings local-summaries on`). Vapor tries your saved local Ollama model first for titles and chapter summaries at zero plan cost. If local Ollama is unavailable, Vapor falls back to your allowed subscription writers. See [Choose what Vapor does by itself](settings.md).

## Commands

| Command | Purpose |
| --- | --- |
| `vapor local` / `vapor local status [--json]` | Show Ollama state, host memory, free disk, recommended model, active settings, and installed models. |
| `vapor local setup [--model <tag>] [--yes]` | Walk through Ollama install, startup, model pull, settings, and warm-up. |
| `vapor local models [--json]` | List curated models with hardware fit and installed local Ollama models. |
| `vapor local pull <model>` | Check free disk space and pull offline weights with live progress. |
| `vapor local use <model> [--hints] [--summaries]` | Save an installed local model and optionally enable hints or local summaries. |
| `vapor local warm [<model>]` | Load the named or saved local model into Ollama memory with a 30-minute keep-alive. |
| `vapor local off` | Turn off `question-hints` and `local-summaries`, and unset `local-model`. |

## Ask your agent

An agent inside a Vapor session can inspect Ollama readiness and hardware fit offline. Downloads and setting changes stay in your own terminal.

```text
Run `vapor local status --json` and `vapor local models --json`. Tell me whether Ollama is running, which curated model fits this computer's memory and disk space, and which models are already installed. Don't download models or change my settings.
```

## Limits

- Only offline Ollama weights qualify. Vapor rejects tags containing `cloud` and entries that report a `remote_host` or `remote_model`.
- Local model requests go to `127.0.0.1:11434` over HTTP/1.1 without redirects, proxies, or credentials.
- OpenCode requires local weights that advertise text completion, tool calling, and at least 16,384 context tokens.
- `vapor local off` turns off local hints and local summaries and unsets `local-model` in `settings.json`. Downloaded weights stay on disk until you remove them with `ollama rm <model>`.
