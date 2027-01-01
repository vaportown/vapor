# Run OpenCode with Ollama or OpenRouter

From your project folder, check the OpenCode installation and saved OpenRouter sign-in offline.

```sh
vapor opencode status --json
```

For a Codex, Claude Code, or Antigravity API key, [add a connection](connections.md). OpenCode has its own setup. If a folder requires a connection, choose another folder for OpenCode.

Run `vapor opencode` in your own terminal. If that isn't a Rex pane, a new tab in Rex opens for it. Type `l` for local Ollama or `o` for paid OpenRouter. Press Enter at the source prompt to cancel. OpenCode runs outside the subscription pool. Vapor applies your `approve-permissions`, `continue-turns`, and weekly allowance settings. Pass `--no-auto-approve`, `--approvals review|off`, or `--no-auto-continue` to restrict a session.

After setup, run `vapor` and press Tab at the prompt to see the OpenCode row. Choose the model marked `local` for Ollama, a suggested OpenRouter model marked `$`, or **Search OpenRouter**.

In **Search OpenRouter**, type part of a model name or ID. Use ↑ and ↓ to move through the results. Press `*` to include models outside the default price and ranking filters. Press Enter to choose a model and return to your draft, or Esc to go back to the list. Your draft stays unsent.

For a new OpenRouter session, review the exact model, folder, rates, hold per request, and tool permissions beside your draft. When you see **Enter start paid**, press Enter once. The session opens in the background. If the terms change before Vapor sends the request to the daemon, review the updated draft. A pane that finds different terms stops before sending the prompt.

For a local model or a resumed conversation, confirm the start in the session pane.

Vapor waits for OpenCode to load the selected provider and model before handing over your prompt. If the model fails to load, Vapor stops and tells you it sent nothing.

Open the session in Vapor to read **Latest** and **History**. Vapor reads the saved requests and completed answers from the active OpenCode profile on this computer. The preview shortens the latest answer locally. An interrupted or failed turn shows its status and leaves the previous answer labeled separately. Opening the session sends nothing to a model.

To return to an OpenCode conversation, open the row under the sessions on the Vapor screen that counts the closed ones. Select the session and press Enter. Vapor uses OpenCode’s saved session ID to continue without sending the original request again. If your personal session used DeepSeek Flash, choose another model from the same source to continue. For a mission worker assigned to DeepSeek Flash, update the mission’s model list and start a new worker. Vapor leaves queued replies unsent. If the session has no saved ID, Vapor restores its request as a draft. Press Enter to open a pane, then review the cost and confirm in that pane to start over.

## Use a local model

Run `vapor local setup` outside an agent session to install or start Ollama and pick an offline model for your memory and disk space (`muse-glimmer-1.5:30b`, `qwen3.5:9b`, or `qwen3.5:4b`). Saving a model with `vapor local setup` or `vapor local use` adds it to the OpenCode `local` row in the Vapor prompt picker (`Tab` on Home). See [Run local open models with Ollama](local-models.md) for the `vapor local` commands.

Run `vapor opencode --local` to use Ollama without an OpenRouter login. Vapor selects the model for a new session if only one installed model qualifies. With several models, enter a number or type part of a name to filter the list. Press Enter on an empty line to cancel.

To skip the list, replace `ID` in `vapor opencode --local ID` with an installed model ID. Check the model and folder before confirming.

On a Mac with at least 32 GB of memory, try [Muse Glimmer 1.5](https://ollama.com/library/muse-glimmer-1.5). This build requires Ollama 0.40.25 or later. Start Ollama and run these commands. The download is about 19.2 GB on Apple silicon.

```sh
vapor local pull muse-glimmer-1.5:30b
vapor opencode --local muse-glimmer-1.5:30b
```

Vapor lists the recognized `30b` and `latest` builds first. OpenCode asks you to review edits, commands, and web access unless you pass `--auto`. A different build under either tag gets read-only tools.

An agent can run `vapor opencode setup local` to request a separate terminal. Choose the model and approve the start there. A terminal opening confirms only the handoff.

## Choose a paid model

OpenRouter bills per request, and linked providers can bill you directly. Zero Data Retention is on by default (`zdr: true`, `data_collection: "deny"`, pinned to vetted endpoint tags), so upstream providers are asked not to retain prompts. OpenRouter safety checks apply. Pass `--no-zdr` to allow other hosts, or use `--local` to keep prompts on your computer.

When you choose OpenRouter in `vapor opencode`, follow the prompts to set a weekly allowance and sign in if needed. The list shows available suggestions, prices, ZDR status, and any traffic ranks and coding scores. Enter a number to pick a model, type text to search OpenRouter, enter `*` to toggle default filters, or press Enter to cancel.

To sign in separately, run `vapor opencode login`. Once connected, list suggested models or search OpenRouter:

```sh
vapor opencode models
vapor opencode models glm
vapor opencode models effort:high
vapor opencode models --max-price 5 --min-bench 40
vapor opencode models --all
```

In Search OpenRouter or at the command line, type `effort:high` to find eligible models that list high effort. Search for `persistent` to find models that advertise it separately. The labels describe [OpenRouter capabilities](https://openrouter.ai/docs/guides/best-practices/reasoning-tokens). Searching leaves [OpenCode variants](https://opencode.ai/docs/models/#variants) and requests unchanged. Even with `--all`, Vapor omits models when it can’t bound the cost of a request.

Home suggests [Mistral 5 Flash](https://openrouter.ai/mistralai/mistral-5-flash) first for everyday edits. Kimi K3.1 Pro and GLM 5.4 are the other paid shortcuts. Your OpenCode preferences can change their order. Review the rates and the amount Vapor reserves before sending a draft.

`vapor opencode models` also suggests Qwen4 35B A3B, GLM 5.3 Flash, MiMo V2.6 Pro, and Muse Glimmer 1.5 when available. Search lists matching suggestions first. It uses OpenRouter programming activity, host counts, and coding scores from `aicharts.io`. The default price limits are $5 per million input tokens and $15 per million output tokens.

Enter a full model ID to see an eligible release even when the default search filters hide it. For example, `vapor opencode models moonshotai/kimi-k3` puts K3 before K3.1 Pro. Zero Data Retention and filters you set with `--max-price`, `--min-bench`, or `--open-weight` apply to exact matches too. Use `--all` for a broader search.

Start with `vapor opencode --model ID`. Review the model, price, ZDR policy, and folder before confirming. A hold reserves room for one request, and the final charge can exceed the hold.

Muse Glimmer 1.5 and models outside the suggestions ask for tool approval in OpenCode unless you pass `--auto`. The other suggested releases follow your approval settings. Reopening a conversation keeps its saved model ID even when a shortcut changes.

Home approves one model per new paid session. To choose additional models, run `vapor opencode` or reopen a personal OpenRouter conversation. At **Start in this folder?**, type `y` to use one model. When other suggested models fit the available balance, allowance, and session settings, type `m` to review their rates and holds. Confirm the list to switch between those models with `/models` in OpenCode. Press Enter without confirming to cancel the start.

Each request uses the selected model’s limits and hold. If its price rises or its approved route disappears, start OpenCode again to review the choices. When you reopen the session, Vapor asks you to confirm the last model used for an accepted request. A switch in `/models` takes effect for future starts once you send a request and the provider accepts it.

## Continue in OpenCode at a subscription limit

Paid fallback starts off. Setting a weekly limit or signing in to OpenRouter leaves it off. Check the switch offline with `vapor opencode status`.

1. Run `vapor opencode login` if you haven’t connected OpenRouter. Vapor suggests $10 a week when you set a limit for the first time.
2. Run `vapor`, press F4, then press N for **New sessions**. Choose **Weekly limit** to set a different amount. OpenRouter requests through Vapor on this computer share the allowance. The week starts Monday at 00:00 UTC.
3. Select **Paid fallback**, choose **On**, and review the model and limit. Press Esc to cancel or confirm to allow automatic paid requests.

With login and client switching on, Vapor checks that Codex, Claude Code, and Antigravity have all reached their limits. The source build also requires every [Grok Build login](logins.md#use-grok-5-beta) you added to be full. A missing sign-in or an unknown reset time keeps fallback off for that turn. Home shows the paid choice for review before you send a new draft. With **Continue incomplete turns** on, a running personal session can hand its unfinished request and recent conversation to OpenCode in the same terminal. OpenRouter can bill you without another confirmation.

Fallback uses Mistral 5 Flash. Vapor requires Zero Data Retention and an endpoint that rules out keeping prompts for safety checks. Rates must be at or below $1 per million input tokens and $3 per million output tokens.

Vapor checks subscription usage again before the first paid request. If a subscription recovers while OpenCode loads, Vapor cancels that request. If the model is unavailable or the next request won’t fit the allowance, Vapor waits.

For automatic continuation, keep the system password store unlocked. Vapor skips the handoff if Keychain on macOS or Secret Service on Linux would need a password prompt.

To stop automatic paid requests, choose **Off** under **Paid fallback**. This keeps your weekly limit. To change the limit from the terminal, run `vapor opencode budget 10` for ten US dollars a week. `vapor opencode budget off` removes the limit for manual starts and turns off paid fallback. Requests already sent can incur charges.

## Disconnect OpenRouter or revoke a key

Run `vapor opencode logout` to disconnect this computer. A successful logout removes the saved sign-in from Keychain on macOS or Secret Service on Linux. Linux requires `secret-tool`. To revoke the Vapor connection on OpenRouter, remove it under [API keys](https://openrouter.ai/settings/keys).

If you entered an OpenRouter API key directly in OpenCode, `vapor opencode logout` cannot revoke it. OpenCode can keep a copy in a separate profile. When you finish using the key, delete only that key from [OpenRouter’s API keys page](https://openrouter.ai/settings/keys).

## Check a pending charge

When a previous charge blocks your draft, press Enter to check for a receipt. Review [OpenRouter activity](https://openrouter.ai/activity) before pressing Ctrl+R to count a missing receipt at the full hold or resume after a charge exceeded the hold. Ctrl+R makes no payment and starts no session. Review the next request separately.

1. While connected, run `vapor opencode usage` to look for a receipt after an interruption.
2. Check [OpenRouter activity](https://openrouter.ai/activity) if the charge remains pending or exceeds the estimate.
3. Run `vapor opencode resolve` only after reviewing the request. If the receipt is missing, you can count the full hold toward the week the request began. This makes no payment. If a charge exceeded the estimate, you can confirm that you want to resume.

Resolve pending requests before buying credits. If your OpenRouter balance runs low, `vapor opencode credits` opens a private checkout. Check who is signed in to OpenRouter before paying. Adding funds leaves a pending request unresolved and keeps your weekly allowance unchanged.
