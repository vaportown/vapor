# Choose what Vapor does by itself

Open **Settings** from the Home footer with F4 or under **Usage**. To revisit your choices, select **Review setup** or press R in Settings. To configure Ollama and offline models, select **Local models** or press L in Settings. To list your settings from your own terminal outside an agent session, run this command.

```sh
vapor settings
```

The list shows each setting, its value, its command name, and any reason you can’t change it. To decide when to spend a free reset, check the current choice, then turn off automatic claims.

```sh
vapor settings claim-resets
vapor settings claim-resets off
```

Use `on` to turn it back on. Add `--json` to print the whole list, including whether you’ve confirmed it. The command needs the local daemon. If it’s stopped, run `vapor daemon start`.

With summaries on, run `vapor settings summarize-sessions` to see which clients may read session text and how much they can use each day. If sessions wait an hour without a new summary, the note explains the delay and when Vapor will try again. You can still turn summaries off.

Turning summaries on with `vapor settings summarize-sessions on` lets Claude read new Claude Code, Codex, and Antigravity sessions. To include new Grok sessions, turn **Summarize sessions** on in Settings when the notice names Grok. If you accepted an earlier notice, turn it off and back on to review the new scope. Claude, Codex, or Antigravity can write those summaries. Grok can supply the chat text.

Accepting that notice also lets Vapor read Codex and Antigravity sessions that began after you turned summaries on, starting with their first turn. Vapor keeps the chapters it already wrote.

Each summary uses the plan allowance of the login that writes it. Vapor uses Trail’s reference prices to count that usage toward a shared daily limit of 20 cents. Vapor charges no separate fee for summaries. To avoid spending paid credits, Vapor skips a Codex login whose credit balance is positive or unclear, even if its plan has room.

If summaries keep waiting, check **Summarize sessions** for the reason. Antigravity needs the default login folder and a current Google AI Pro or Google AI Ultra plan. When the usage report omits the account and plan, Vapor checks the signed-in account and compares both usage windows and reset times to the client’s status line. It checks again before sending any session text. A missing or conflicting reading keeps the turn in the queue.

Empty plugin folders you control are fine. If Vapor cannot rule out plugins or hooks, it skips that login. You can use another eligible client and keep your plugins. If Trail has no price for Gemini Helium, Vapor can try another client you approved. Otherwise the turn waits for a price. Vapor keeps your model choice and spending limit.

## Pick a default model for each client

Home tries **Codex → Claude → Antigravity → Grok** by default. With Codex available, a fresh profile starts with Astra. Run `vapor`, press F4, then press N for **New sessions**.

1. Under **Home starts with**, choose the client to move to the front. Repeat to arrange the others. Home skips clients you haven’t set up.
2. Select **Codex**, then **Astra**. Select **Claude Code**, then **Opus**. You can save them in either order.
3. Press Esc to return. Check the model above the prompt. To use Sonnet once, press Tab and choose it. To keep Sonnet for Claude Code, press Ctrl+S in the picker. Home keeps starting with Codex. Saving never sends your draft.

At a limit, Vapor looks for another login with the same client first. If a session has moved, it can return to the original client. Vapor uses your order for the other clients. [Paid fallback in OpenCode](opencode.md#continue-in-opencode-at-a-subscription-limit) starts off.

For offline hints, summaries, or OpenCode, press L in Settings to [choose a local model](local-models.md). This leaves your subscription choices alone.

To check a fresh terminal start without starting a client, run this in your project.

```sh
vapor connections here
```

With subscription logins and no connection default or folder rule, `vapor codex` uses Astra and `vapor claude` uses Opus. Choose **Antigravity** to set the model for `vapor agy`. A family follows its latest release on an eligible login. **Automatic** follows the available models. Fable requires an explicit choice.

If a saved model disappears, Home shows the alternative before you send. The terminal command stops if it can’t verify your saved model. Your choice stays saved. A native model flag, a resume, or a choice for one session leaves your defaults alone. If `CODEX_HOME` or `CLAUDE_CONFIG_DIR` selects a separate login, that client chooses its own model. With either variable set, the preview marks that client’s offer as unverified.

### If you also use a connection

A [connection](connections.md#remember-a-connection-for-one-client) has its own model and payer label. Suppose you save `work` for Codex. Then `vapor codex` uses `work`, and `vapor codex --subscription` uses your saved subscription model once. A folder rule can require a connection. Check the rule with `vapor connections here`.

In **New sessions**, choose a subscription model to switch back. Check the change and confirm, or press Esc to keep both choices. Editing a model in the file below only changes the subscription choice. If you use connections alone, choose a connection by name and check its model and payer label.

### Use a file instead

Vapor saves these choices in `~/.config/vapor/config.toml`. On Linux, a fresh setup can use `$XDG_CONFIG_HOME/vapor/config.toml` instead. Use **New sessions** or edit the same file. If you have an `[update]` section, keep it. Add `[defaults]` once.

```toml
[defaults]
order = ["codex", "claude", "agy", "grok"]
codex = "astra"
claude = "opus"
agy = "neon"
```

List each subscription client once in `order`. Vapor adds [Grok Build](logins.md#use-grok-build) last when it reads a three-client order. A saved `home = "claude"` without `order` puts Claude first and keeps the default order for the others. If you set both, put the client from `home` first in `order`.

Change `codex` to `"sol"` and `claude` to `"sonnet"` for a different pair. Omit a model setting to use Automatic for that subscription.

| Setting | Choices |
| --- | --- |
| `order` | `["codex", "claude", "agy", "grok"]` in any order |
| `home` | `codex`, `claude`, `agy`, `grok` |
| `codex` | `astra`, `sol`, `terra` |
| `claude` | `opus`, `sonnet`, `fable` |
| `agy` | `neon`, `carbon`, `helium`, `claude-opus`, `claude-sonnet` |
| `grok` | `grok` for the newest supported Grok release on the selected login |

Vapor imports saved subscription choices once on upgrade. Values you put in the file take precedence. Recent folders and sessions stay separate. If a setting is invalid, fix the line Vapor names before saving again. A TOML syntax error also prevents update checks.

### Choose how much effort to use

**Default effort** starts at **Best**. It uses persistent when a Codex model offers it and the highest effort otherwise. **Balanced** uses medium when available. An effort saved for a specific model takes precedence. To follow the default again, select the model’s **Reset** row under **New sessions**. This keeps the model.

To use Balanced with a higher effort for Astra, add these lines at the end of the `[defaults]` example.

```toml
effort = "balanced"

[defaults.efforts]
astra = "high"
```

Use `low`, `medium`, `high`, `xhigh`, or `max` where available. Codex also supports `persistent` on eligible models. For Ultra on a supported Claude Code or Codex model, add `ultra = ["opus"]` under `[defaults]`. Leave the model’s effort unset or choose `xhigh` or `max`. For one prompt, type `@astra @max` or use Shift+Tab to cycle through the choices.

The terminal keeps the command name `model-quality`. These commands read the setting, choose Balanced, and restore Best. They preserve your models and their saved efforts.

```sh
vapor settings model-quality
vapor settings model-quality balanced
vapor settings model-quality best
```

**Ask your agent**

```text
Run vapor connections here --json in this folder. Tell me which model a fresh Codex session would use and who would pay. Separate my saved choice from what you can verify. Leave the settings alone and don’t start a session.
```

## What each setting controls

After you add a login, Vapor suggests **Best** for **Default effort** and selects the first six switches on the first-run list. **Local question hints** starts off there, and **Local session summaries** starts off in Settings. To change a switch, select the row and press Space. Press Enter on **Keep these** to confirm. Vapor waits for confirmation before starting Shepherd or sending text for automatic summaries. Updates preserve your choices, including a decision to turn summaries off.

| Setting | What Vapor does and uses | When off | Where Vapor saves it |
| --- | --- | --- | --- |
| **Claim usage resets** (`claim-resets`) | Claims a free reset at a limit if a third of a week comes back, or less when no other login has room. A full five-hour limit alone never uses one. Vapor also claims one before the offer expires. It never buys one. | Vapor still checks for offers and asks when you can use one. | `settings.json` |
| **Approve routine permissions** (`approve-permissions`) | Can [share client files](logins.md#share-a-login-that-has-its-own-files) on a login where you haven’t chosen what to keep. Answers the trust question for the launch folder. If a mission starts at the root of the main or a linked Git worktree, Vapor can trust that repository for a worker in another worktree. A wider folder or a folder the session moved to otherwise needs prior trust on a login of the same client. When a session moves to another login, your yes to either Claude Code or Codex counts. So does your yes to a folder that you added in the session. Vapor also repeats your answer about files that the project imports. If one of your Codex logins has the folder as `untrusted`, the question in Codex waits for you. Rules or a model on one of your logins can check a tool request and allow it once. In plan mode or a read-only sandbox, requests wait for you. So does what Claude Code asks in its auto mode, which allows routine actions itself. | Vapor leaves requests to you. | `mode` in `approvals.json` |
| **Continue incomplete turns** (`continue-turns`) | Retries after an error or limit. A model can read the request and reply and ask the agent to finish work it missed. These turns use your allowance. | Vapor sends no automatic continuation, recap, or follow-up. From its next start, Claude Code also asks you at a limit instead of going on by itself. | `settings.json` and `auto_followup` in `approvals.json` |
| **Switch logins at usage limits** (`switch-logins`) | Uses another login in the same pane. Vapor can copy Claude Code and Codex conversations. Between [Antigravity logins with different folders](logins.md#keep-two-antigravity-logins-ready), Vapor starts a conversation with a handoff. A session never moves to a [separate login](logins.md) or away from it. A new session starts with an equal model that has room when your default has none. The prompt says which and why before you press Enter. | The session waits for its own login. You can still switch by hand. | `settings.json` |
| **Run Vapor Shepherd** (`shepherd`) | Starts a [health check](missions.md#find-unfinished-work-with-vapor-shepherd) that uses your logins. A new mission runs every two hours by default and uses `gh` to [check your open GitHub PRs](missions.md#find-a-pr-you-opened-outside-vapor). Each hour the daemon can remove one merged Git worktree from an ended session after seven idle days. It keeps branches, session history, and copies with changes or extra files. See `vapor shepherd reclaim --status` or pause automatic removal with `vapor shepherd reclaim --worktrees --pause`. | Stops automatic worktree cleanup and pauses active Shepherd missions. Keeps their briefs, logs, and any custom cleanup schedules. You can run a sweep by hand. | Mission status in `vapor.db`, or the initial opt-out in `settings.json` |
| **Summarize sessions** (`summarize-sessions`) | Claude reads session text to write titles and [chapter summaries](prompt-history.md). If no Claude login can write, Codex or Antigravity can take its place with your permission. For a Codex login kept in the Mac's keychain, the summary process gets your home folder so that macOS can open the keychain. Every other login gets an empty one. | No new automatic summaries. Your first request supplies a title. | `automatic_summaries` and `automatic_summary_fallbacks` in `vapor.db` |
| **Local session summaries** (`local-summaries`) | When **Summarize sessions** is also on, writes titles and chapters with your [local Ollama model](local-models.md) first at zero plan cost. | Summaries use your allowed subscription logins only. | `settings.json` and `automatic_summary_fallbacks` in `vapor.db` |
| **Local question hints** (`question-hints`) | Sends one possible question line to [Muse Glimmer 1.5](https://ollama.com/library/muse-glimmer-1.5) or your chosen local model in Ollama. The model can confirm whether to highlight it. Only you can answer. | Vapor uses its built-in reader and shows the original question. | `settings.json` |
| **Also switch to another client** (`other-clients`) | When switching is on and the original client has no room, another client can receive recent turns and screen output. Vapor tries clients in your subscription order. Among eligible logins for a client, it prefers the one whose week resets first, unless the sessions there would soon use it up. The session keeps its effort there, and Ultra stays on or off. If you pick another effort in that client, the session keeps it when it comes back. | The session stays with its client. | `policy.allow_cross_provider` in `pool.json` |
| **Close finished sessions** (`close-finished`) | With **Continue incomplete turns** on, closes a background Rex pane after a completion review and one minute at an empty prompt. See the conditions below. | Keeps the pane open. This switch starts off. | `settings.json` |
| **Session details in Rex** (`session-details`) | Shows a summary below each interactive session in Rex. Press F6 to [read the details](notifications.md#read-details-in-a-rex-pane), including the brief and worker status in a mission. | Gives the rows and F6 back to the client. You can still expand a question with Ctrl+Q and then F6. | `settings.json` |
| **Questions below their session** (`session-questions`) | Shows a question below Claude Code, Codex, Antigravity, or Grok Build, and below OpenCode in Rex. Press Ctrl+Q there to [answer it](notifications.md#answer-in-the-session-that-asks). | The question waits under **Needs you** only. | `settings.json` |
| **Renew sign-ins** (`renew-sign-ins`) | Uses the matching Vapor Browser profile to [renew a Claude Code sign-in](harness-sign-in.md) a week before the latest end date or a day before the earliest, whichever comes first. | Vapor warns you and leaves renewal to you. | `settings.json` |

For new Claude Code, Codex, Antigravity, and Grok Build sessions you start in Vapor, a final answer must confirm the whole request is complete. Vapor rereads the saved exchange and checks for open work, watches, and drafts. A session waiting for pull requests shows **Landing**. OpenCode stays open because Vapor cannot check its draft.

Select **Done** to read the answer from the saved conversation. Press Ctrl+A to archive it in Closed or Ctrl+R to reopen it in Rex. If the answer changed or disappeared, Vapor offers to reopen the session.

To set up Ollama and a local model for hints, summaries, or OpenCode, press L in Settings or run `vapor local setup`. See [Run local open models with Ollama](local-models.md) for curated models, disk checks, and `vapor local` commands. Vapor skips question hints when Ollama is busy with another question or takes more than 1.5 seconds. Turn hints off with `vapor settings question-hints off`, or turn off both local features and unset the saved model with `vapor local off`. A saved `question-hints` choice takes precedence over `VAPOR_QUESTION_MODEL=muse-glimmer-1.5` on the service.

When you turn off **Also switch to another client**, Vapor keeps a copy of that choice in `settings.json`.

Switch changes apply to the next decision, including in open sessions. A client already running its own reviewer can still act before Vapor sees a request. [Missions](missions.md) have their own instructions to keep going. Pause a mission to stop it.

**Keep awake** (F12) and, on a Mac, **Keep unlocked** (Shift+F12) are in the Home footer and the Mac menu bar instead of this list. They act at once. Vapor saves your choice as `wake` in `settings.json` and reads it when its service starts, so an update or a restart leaves the switches as they were.

## What can override a setting

With `VAPOR_SHEPHERD=0` in the service environment, Vapor skips scheduled Shepherd checks and refuses to enable them. It keeps the saved mission. A [disk watch](missions.md#check-disk-space-before-a-build) has its own controls.

The service can turn off claims, switches, or renewals with `VAPOR_AUTO_CLAIM_RESET=0`, `VAPOR_AUTO_SWITCH_SLOT=0`, or `VAPOR_AUTO_RENEW_SIGN_IN=0`. For permissions, `VAPOR_APPROVALS=off` leaves requests to you. With `review`, you also see the judge’s advice. Keeping permissions off preserves an existing `review` choice.

Once you confirm the list, Vapor can follow up even with automatic approvals off. Before then, follow-ups require automatic approvals.

A session keeps the limits you gave it at launch. For example, `--approvals off`, `--approvals review`, and `--no-auto-approve` also stop follow-ups. To keep retries but skip follow-ups, use `--no-auto-followup` or `VAPOR_AUTO_FOLLOWUP=0`.

The JSON files normally live in `~/.config/vapor/`. If Vapor can’t read `settings.json` or `approvals.json`, it names the file under **Needs you**. Run `vapor doctor`, correct the file, then check `vapor settings` again.
