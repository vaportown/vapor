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

Turning summaries on with `vapor settings summarize-sessions on` gives Claude permission to read new sessions. To allow Codex and Antigravity too, accept **Summarize sessions** when the screen names all three clients.

Accepting that notice also lets Vapor read Codex and Antigravity sessions that began after you turned summaries on, starting with their first turn. Vapor keeps the chapters it already wrote.

Each summary uses the plan allowance of the login that writes it. Vapor uses Trail’s reference prices to count that usage toward a shared daily limit of 20 cents. Vapor charges no separate fee for summaries.

## What each setting controls

After you add a login, Vapor suggests **Best** for **Model quality** and selects the first six switches on the first-run list. **Local question hints** starts off there, and **Local session summaries** starts off in Settings. To change a switch, select the row and press Space. Press Enter on **Keep these** to confirm. Vapor waits for confirmation before starting Shepherd or sending text for automatic summaries. Updates preserve your choices, including a decision to turn summaries off.

**Model quality** sets the effort for new sessions. **Best** uses persistent on Codex models that offer it and the highest effort otherwise. **Balanced** uses medium. A saved effort for the model takes precedence.

Type `@astra @max` in the prompt to use max for one session. Choose `@persistent` to let Codex [spend longer on a turn](https://developers.openai.com/api/docs/guides/persistent-reasoning). Shift+Tab cycles through the choices. Ultra and persistent are separate choices. A fresh `vapor codex` with no options uses the same default when Vapor can reach the local service. Run `vapor settings model-quality` to see the current choice. Use `vapor settings model-quality balanced` to change it or `vapor settings model-quality best` to restore the default. Vapor saves the choice in `settings.json`.

| Setting | What Vapor does and uses | When off | Where Vapor saves it |
| --- | --- | --- | --- |
| **Claim usage resets** (`claim-resets`) | Claims a free reset at a limit if a third of a week comes back, or less when no other login has room. A full five-hour limit alone never uses one. Vapor also claims one before the offer expires. It never buys one. | Vapor still checks for offers and asks when you can use one. | `settings.json` |
| **Approve routine permissions** (`approve-permissions`) | Can [share client files](logins.md#share-a-login-that-has-its-own-files) on a login where you haven’t chosen what to keep. Answers the trust question for the launch folder. If a mission starts at the root of the main or a linked Git worktree, Vapor can trust that repository for a worker in another worktree. A wider folder or a folder the session moved to otherwise needs prior trust on a login of the same client. When a session moves to another login, your yes to either Claude Code or Codex counts. So does your yes to a folder that you added in the session. Vapor also repeats your answer about files that the project imports. If one of your Codex logins has the folder as `untrusted`, the question in Codex waits for you. Rules or a model on one of your logins can check a tool request and allow it once. In plan mode or a read-only sandbox, requests wait for you. So does what Claude Code asks in its auto mode, which allows routine actions itself. | Vapor leaves requests to you. | `mode` in `approvals.json` |
| **Continue incomplete turns** (`continue-turns`) | Retries after an error or limit. A model can read the request and reply and ask the agent to finish work it missed. These turns use your allowance. | Vapor sends no automatic continuation, recap, or follow-up. From its next start, Claude Code also asks you at a limit instead of going on by itself. | `settings.json` and `auto_followup` in `approvals.json` |
| **Switch logins at usage limits** (`switch-logins`) | Uses another login in the same pane. Vapor can copy the conversation to that login or change Antigravity’s active login. A session never moves to a [separate login](logins.md) or away from it. A new session starts with an equal model that has room when your default has none. The prompt says which and why before you press Enter. | The session waits for its own login. You can still switch by hand. | `settings.json` |
| **Run Vapor Shepherd** (`shepherd`) | Starts a [health check](missions.md#find-unfinished-work-with-vapor-shepherd) that uses your logins. A new mission runs every two hours by default. | Pauses active Shepherd missions and keeps their briefs and logs. You can run a sweep by hand. | Mission status in `vapor.db`, or the initial opt-out in `settings.json` |
| **Summarize sessions** (`summarize-sessions`) | Claude reads session text to write titles and [chapter summaries](prompt-history.md). If no Claude login can write, Codex or Antigravity can take its place with your permission. For a Codex login kept in the Mac's keychain, the summary process gets your home folder so that macOS can open the keychain. Every other login gets an empty one. | No new automatic summaries. Your first request supplies a title. | `automatic_summaries` and `automatic_summary_fallbacks` in `vapor.db` |
| **Local session summaries** (`local-summaries`) | When **Summarize sessions** is also on, writes titles and chapters with your [local Ollama model](local-models.md) first at zero plan cost. | Summaries use your allowed subscription logins only. | `settings.json` and `automatic_summary_fallbacks` in `vapor.db` |
| **Local question hints** (`question-hints`) | Sends one possible question line to [Muse Glimmer 1.5](https://ollama.com/library/muse-glimmer-1.5) or your chosen local model in Ollama. The model can confirm whether to highlight it. Only you can answer. | Vapor uses its built-in reader and shows the original question. | `settings.json` |
| **Also switch to another client** (`other-clients`) | When switching is on and the original client has no room, another client can receive recent turns and screen output. The login whose week resets first takes the session, unless the sessions there would soon use it up. Antigravity comes last. A login without an equal model never takes the session. The session keeps its effort there, and Ultra stays on or off. If you pick another effort in that client, the session keeps it when it comes back. | The session stays with its client. | `policy.allow_cross_provider` in `pool.json` |
| **Renew sign-ins** (`renew-sign-ins`) | Uses the matching Vapor Browser profile to [renew a Claude Code sign-in](harness-sign-in.md) a week before the latest end date or a day before the earliest, whichever comes first. | Vapor warns you and leaves renewal to you. | `settings.json` |

To set up Ollama and a local model for hints, summaries, or OpenCode, press L in Settings or run `vapor local setup`. See [Run local open models with Ollama](local-models.md) for curated models, disk checks, and `vapor local` commands. Vapor skips question hints when Ollama is busy with another question or takes more than 1.5 seconds. Turn hints off with `vapor settings question-hints off`, or turn off both local features and unset the saved model with `vapor local off`. A saved `question-hints` choice takes precedence over `VAPOR_QUESTION_MODEL=muse-glimmer-1.5` on the service.

When you turn off **Also switch to another client**, Vapor keeps a copy of that choice in `settings.json`.

Switch changes apply to the next decision, including in open sessions. A client already running its own reviewer can still act before Vapor sees a request. [Missions](missions.md) have their own instructions to keep going. Pause a mission to stop it.

## What can override a setting

With `VAPOR_SHEPHERD=0` in the service environment, Vapor skips scheduled Shepherd checks and refuses to enable them. It keeps the saved mission. A [disk watch](missions.md#check-disk-space-before-a-build) has its own controls.

The service can turn off claims, switches, or renewals with `VAPOR_AUTO_CLAIM_RESET=0`, `VAPOR_AUTO_SWITCH_SLOT=0`, or `VAPOR_AUTO_RENEW_SIGN_IN=0`. For permissions, `VAPOR_APPROVALS=off` leaves requests to you. With `review`, you also see the judge’s advice. Keeping permissions off preserves an existing `review` choice.

Once you confirm the list, Vapor can follow up even with automatic approvals off. Before then, follow-ups require automatic approvals.

A session keeps the limits you gave it at launch. For example, `--approvals off`, `--approvals review`, and `--no-auto-approve` also stop follow-ups. To keep retries but skip follow-ups, use `--no-auto-followup` or `VAPOR_AUTO_FOLLOWUP=0`.

The JSON files normally live in `~/.config/vapor/`. If Vapor can’t read `settings.json` or `approvals.json`, it names the file under **Needs you**. Run `vapor doctor`, correct the file, then check `vapor settings` again.
