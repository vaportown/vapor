# Run OpenCode with Ollama or OpenRouter

<!-- claim[opencode.supervised] -->
Use [Vapor 0.7.79](https://github.com/vaportown/vapor/releases/tag/v0.7.79) or later on macOS or Linux. In a separate terminal, open your project and run `vapor opencode`. You approve tools in OpenCode. Vapor leaves these sessions out of automatic follow-ups and subscription rotation.

<!-- claim[opencode.supervised] -->
At **Choose a source**, type `l` for local Ollama, `o` for paid OpenRouter Auto, or `m` for OpenRouter models, usage and credits. Press **Enter** to confirm your choice. Type `q` to cancel. Older versions can open paid setup on a blank line.

<!-- claim[opencode.supervised] -->
When you see **Enter cancels**, a blank answer cancels the choice. If Ollama lists only one model and it passes Vapor’s checks, you can review it right away. OpenRouter Auto also goes straight to review when your connection is ready. Check the model, tools and folder. Type `y` to start.

<!-- claim[opencode.supervised] -->
In Vapor’s terminal, press `o` when you see **OpenCode** during setup or on the Pool screen. Starting OpenCode closes that workspace. In 0.7.79, opening the chooser already closes the workspace, so copy any draft elsewhere first.

## Choose a model source

<!-- claim[opencode.supervised] -->
| To use | Run | Before you start |
| --- | --- | --- |
| Local Ollama model | `vapor opencode --local` | Start Ollama and install a text model with tool support. Vapor checks that the weights advertise at least 16,384 context tokens. |
| OpenRouter Auto | `vapor opencode --auto` | Choose a weekly allowance on first connection and approve the sign-in in your browser. Auto picks an eligible open-weight model for each request. |
| One OpenRouter model | `vapor opencode --model <organization/model>` | Replace `<organization/model>` with an eligible ID. After sign-in, `vapor opencode models` lists available Auto defaults. |

<!-- claim[opencode.supervised] -->
For other IDs, check `vapor opencode --help`. If it shows `models --all`, run `vapor opencode models --all` in a personal terminal after sign-in. The list shows tool permissions, step limits, and the maximum hold per request. Listing models sends no prompt and reserves no funds. Vapor checks your funds before you start.

<!-- claim[opencode.supervised] -->
Local inference uses the Ollama server on this computer. Vapor never switches a local session to OpenRouter. Commands and web tools you approve can use the network. If your model changes on disk, run `vapor opencode --local` again and select the installed weights.

<!-- claim[opencode.supervised] -->
If a model lacks tool support and you have others installed, press `y` when prompted to choose again. On 0.7.79 and 0.7.80, run `vapor opencode --local` again. A pin such as `vapor opencode --local <ID>` stops if the model is unavailable or incompatible.

<!-- claim[opencode.supervised] -->
With OpenRouter, prompts and code can reach OpenRouter and its model hosts. OpenRouter bills per request. Linked providers may also bill you directly.

<!-- claim[opencode.supervised] -->
Check the folder, model choices, and tool permissions before confirming. Vapor 0.7.79 offers to install its own verified copy of OpenCode 2.6.4. Local models with fewer than 32 billion parameters or an unknown count get read-only tools and up to two steps per prompt. The same limits apply to OpenRouter models outside the Auto list. Other models get up to eight steps. Each OpenRouter step can cost money.

## If a local model rejects a long prompt

<!-- claim[opencode.supervised] -->
Ollama can load a model with less context than its weights support. Run `ollama ps` while the model is loaded and check **CONTEXT**. [Ollama’s OpenCode guide](https://docs.ollama.com/integrations/opencode) calls for at least 64K. Start a shorter conversation or [increase the context in Ollama](https://docs.ollama.com/context-length) if you have enough memory. Run `ollama ps` again to verify the new size.

## Automatic summaries

<!-- claim[history.automatic] -->
Vapor excludes OpenCode sessions from automatic summaries, even with `--source all`. If you [allow `opencode` as a backup](prompt-history.md#decide-who-can-summarize-when-sonnet-is-busy), Vapor can send eligible Claude Code, Codex and Antigravity turns to a small Ollama model on this computer without starting OpenCode or spending OpenRouter credit.

## Have an agent prepare OpenCode

<!-- claim[opencode.supervised] -->
Ask your agent to run `vapor opencode setup local` in your project folder. In the separate terminal, choose a model if asked and review it before starting. You can do this while an OpenRouter charge needs review.

<!-- claim[opencode.supervised] -->
An agent can run `vapor opencode status --json` offline to check Vapor’s copy of OpenCode and the saved OpenRouter sign-in. A saved sign-in can expire. Vapor checks for Ollama models when you start local setup.

<!-- claim[opencode.supervised] -->
To prepare OpenRouter, ask your agent to run `vapor opencode setup`. Choose the allowance in the terminal and approve sign-in in your browser. Keep API keys out of the chat. If a separate terminal can’t open, run the suggested command yourself.

## Check a terminal request from a local app

<!-- claim[opencode.supervised] -->
On macOS or Linux, read `vapor opencode --help` first. If it lists the exact command below, run that command once from the project folder. Vapor 0.7.81 lacks these options. A person can use `vapor opencode` directly instead.

<!-- claim[opencode.supervised] -->
Use `vapor opencode setup --json` to let the person choose in Terminal. This opens the source chooser without checking the OpenRouter profile. If the person chose a source in the app, use `vapor opencode setup local --json` for Ollama or `vapor opencode setup auto --json` for paid OpenRouter Auto. Only a local app or personal terminal can request this reply. An agent can use the setup commands above.

<!-- claim[opencode.supervised] -->
An app can pass `VAPOR_OPENCODE_PROJECT_ID` to that command alone. Use the chosen folder’s device and inode as unsigned decimal numbers in the form `device:inode`, without leading zeros. An invalid or mismatched value returns `blocked` before any request. The value grants no access. The terminal checks the folder again before acknowledging it.

<!-- claim[opencode.supervised] -->
Exit 0 means Vapor returned one line of JSON. Check version 1, the exact source you requested (`choose`, `ollama` or `openrouter`), and the status. For example, during OpenRouter sign-in on this computer, Auto returns `{"version":1,"source":"openrouter","status":"busy"}`.

<!-- claim[opencode.supervised] -->
`busy` means wait for sign-in, checkout, or the current request to finish. `review_required` means check the pending charge. Both apply only to `openrouter`. `blocked` means Vapor could not send the terminal request.

<!-- claim[opencode.supervised] -->
`requested` means the terminal reached the project folder. The person must continue there. It leaves the model choice, tool approvals, charges, and session start unconfirmed. With `unconfirmed`, a terminal may have opened. Check for it before trying again. Do the same for missing or unexpected output. Never retry automatically.

## Disconnect OpenRouter or revoke a key

<!-- claim[opencode.supervised] -->
Run `vapor opencode logout` to disconnect this computer. A successful logout removes the saved sign-in from Keychain on macOS or Secret Service on Linux. Linux requires `secret-tool`. To revoke the Vapor connection on OpenRouter, remove it under [API keys](https://openrouter.ai/settings/keys).

<!-- claim[opencode.supervised] -->
If you entered an OpenRouter API key in OpenCode with [Vapor 0.7.76](https://github.com/vaportown/vapor/blob/55ae87f974555463cac643e28db34481c8dabe83/crates/vapor/src/command/opencode.rs#L226-L242), OpenCode saved it in a separate profile. Neither upgrading nor running `vapor opencode logout` revokes that key on OpenRouter. If you’ve finished using it, delete only that key from [OpenRouter’s API keys page](https://openrouter.ai/settings/keys).

## Check a pending charge

<!-- claim[opencode.supervised] -->
Vapor reserves an estimated cost before each paid request. The final charge can exceed that estimate. To set a weekly allowance of five US dollars on this computer, run `vapor opencode budget 5`. The week starts Monday at 00:00 UTC.

<!-- claim[opencode.supervised] -->
1. While connected, run `vapor opencode usage` to look for a receipt after an interruption.
2. Check [OpenRouter activity](https://openrouter.ai/activity) if the charge remains pending or exceeds the estimate.
3. Run `vapor opencode resolve` only after reviewing the request. Confirming a missing receipt counts the full reservation toward the week the request began. It makes no payment. If a charge exceeded the estimate, you can confirm that you want to resume.

<!-- claim[opencode.supervised] -->
Resolve pending requests before buying credits. If your OpenRouter balance runs low, `vapor opencode credits` opens a private checkout. Check who is signed in to OpenRouter before paying. Adding funds leaves a pending request unresolved and keeps your weekly allowance unchanged.
