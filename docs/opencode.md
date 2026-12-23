# Run OpenCode with Ollama or OpenRouter

Check setup from your project folder. This command reads the installation and saved sign-in status without starting a model.

```sh
vapor opencode status --json
```

OpenCode runs outside the subscription pool. Vapor leaves tool approvals to you and keeps the session on the model you select.

## Use a local model

Run `vapor opencode --local` and select an installed Ollama model. Check the folder before starting. To name the model yourself, pass its ID after `--local`. If the prompt is too long, run `ollama ps` and check the loaded context size.

An agent can run `vapor opencode setup local` to request a separate terminal. Choose the model and approve the start there. A terminal opening confirms only the handoff.

## Choose a paid model

OpenRouter bills per request. Prompts and code can reach OpenRouter and the model host. Set a weekly allowance and complete sign-in yourself before choosing a model.

```sh
vapor opencode login
vapor opencode models
vapor opencode models --all
```

The first list shows suggested IDs. The second includes eligible IDs, tool limits, and maximum holds. Run `vapor opencode --model ID` with an ID from the list. Review the model and folder before confirming. A hold reserves room for a request. The final charge can exceed the hold.

## Disconnect OpenRouter or revoke a key

Run `vapor opencode logout` to disconnect this computer. A successful logout removes the saved sign-in from Keychain on macOS or Secret Service on Linux. Linux requires `secret-tool`. To revoke the Vapor connection on OpenRouter, remove it under [API keys](https://openrouter.ai/settings/keys).

If you entered an OpenRouter API key in OpenCode with [Vapor 0.7.76](https://github.com/vaportown/vapor/blob/55ae87f974555463cac643e28db34481c8dabe83/crates/vapor/src/command/opencode.rs#L226-L242), OpenCode saved it in a separate profile. Neither upgrading nor running `vapor opencode logout` revokes that key on OpenRouter. If you’ve finished using it, delete only that key from [OpenRouter’s API keys page](https://openrouter.ai/settings/keys).

## Check a pending charge

Vapor reserves an estimated cost before each paid request. The final charge can exceed that estimate. To set a weekly allowance of five US dollars on this computer, run `vapor opencode budget 5`. The week starts Monday at 00:00 UTC.

1. While connected, run `vapor opencode usage` to look for a receipt after an interruption.
2. Check [OpenRouter activity](https://openrouter.ai/activity) if the charge remains pending or exceeds the estimate.
3. Run `vapor opencode resolve` only after reviewing the request. Confirming a missing receipt counts the full reservation toward the week the request began. It makes no payment. If a charge exceeded the estimate, you can confirm that you want to resume.

Resolve pending requests before buying credits. If your OpenRouter balance runs low, `vapor opencode credits` opens a private checkout. Check who is signed in to OpenRouter before paying. Adding funds leaves a pending request unresolved and keeps your weekly allowance unchanged.
