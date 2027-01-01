# Wake an open session

Use a monitor when closing the conversation should end the watch. It can wake the same session across login and client switches. For a report you need even after closing the conversation, [start a mission](missions.md#choose-what-wakes-the-mission).

Suppose a beta build is in review. Ask your agent to “Remind me here in 15 minutes to check the review.” Inside an open Vapor session, the agent can run this command.

```sh
vapor monitor add --in 15m --key beta-reminder "Remind me here to check the beta review."
```

The timer sends your prompt to this conversation. It cannot read the review status itself. If you want the agent to keep checking until approval, give that job to a mission instead.

Use the [terminal installer](../README.md#install-by-hand) for the CLI and service. Keep `vapord` running. GitHub Actions watches also require an authenticated GitHub CLI (`gh`) where `vapord` can find it.

## Watch a GitHub Actions workflow run

To get one run’s conclusion in this conversation, supply the HTTPS URL or `owner/repo#id`. Use the full URL for GitHub Enterprise. Replace the example with a run you can read.

```sh
vapor monitor add --github-run vaportown/vapor#52040951746 \
  --label "Release build" \
  --key release-build-52040951746 \
  "Verify the published assets and report any failed job."
```

To follow one attempt, use `owner/repo#123456@2` or a run URL ending in `/attempts/2` with matching builds of `vapor` and `vapord` from this source. An earlier attempt cannot complete this monitor. If the work needs an owner after the session ends, use a [mission wait](missions.md#wait-for-one-result-and-keep-other-work-moving).

Vapor prints the monitor ID, polling interval, and session. For example, a build watch might print the following line.

```text
Watching Release build (mon-example, polling every 1m, session example). Closing or resetting that session ends the monitor.
```

`vapord` polls `gh api repos/<owner>/<repo>/actions/runs/<id>` every minute by default (configurable with `--every`, minimum `30s`). Polling uses no model turns. When GitHub reports `status: "completed"`, `vapord` queues one wake line with the run conclusion (`success`, `failure`, `cancelled`, and so on) and your next-step prompt.

## Repeat a reminder in this conversation

Use `--every` for repeated prompts while you work here. This example asks for up to three reminders within 40 minutes. Vapor skips duplicate wakes while an earlier prompt waits in the inbox.

```sh
vapor monitor add --every 10m --max-checks 3 --until 40m \
  --key beta-reminder-loop "Remind me here to check the beta review."
```

Retry with the same `--key` to get the active monitor in this session. If you change the target, interval, lifetime, check limit, label, or prompt, Vapor keeps the original work. It reports the difference on stderr and exits successfully. With `--json`, stdout contains the active record. Otherwise stdout stays empty for a conflict. Use a different key to monitor both targets, or reuse the key after the original monitor finishes.

For API clients, the `X-Vapor-Monitor-Registration` response header on `POST /v1/monitors` distinguishes `created` (201), `replayed` (200), and `conflict` (200). Each response contains the active monitor.

On each recurring check before the final one, `vapord` reminds the session to run `vapor monitor done <id>` once the watched work finishes.

## Inspect, complete, or remove monitors

List this session’s watches. Replace `mon-example` with an ID from the list.

```sh
vapor monitor ls
vapor monitor show mon-example
```

Run one of the following commands. Use `done` when the work finishes or `rm` to cancel the watch early.

```sh
vapor monitor done mon-example --note "Read the build log"
vapor monitor rm mon-example
```

Every subcommand accepts `--json` for machine-readable output. Pass `--all` to `vapor monitor ls` to include finished monitors. Outside a Vapor session, `vapor monitor ls` lists active monitors across all sessions on this host. Pass `--session <id>` to filter `ls` to one session, or to name a live target session for `vapor monitor add`.

## Choose the right watch

| What you need | Use |
| --- | --- |
| A prompt here once or at intervals | `vapor monitor add --in` or `--every` |
| The result of one GitHub Actions run here | `vapor monitor add --github-run` |
| One GitHub Actions result on github.com after this session closes | [`vapor mission create`](missions.md#choose-what-wakes-the-mission) with `--github-run` and `--notify-only` |
| Fresh observations until a condition holds, even after you leave | A [mission](missions.md#choose-what-wakes-the-mission) with `--every` and `--until-done` |
| Checks on a pull request as its commits change | [`vapor land --no-merge`](landing.md) |
| Follow-up after a pull request merges | [`vapor prs track`](session-messaging-and-pr-shepherd.md) |

[Tracking a request](work.md) records the next step. Transferring it leaves the monitor with its original session. If you only need to watch a workflow in the foreground, use `gh run watch`.

## Move a check to a mission

1. Run `vapor monitor show mon-example --json` in the original session. Record the target, next check, and time left. Read the conversation for the last result and any lookup in progress.
2. Check `vapor mission list` for the same work. If needed, [preview the mission](missions.md#choose-what-wakes-the-mission) with the last observation and remaining limits in the brief. Use `--next` with the next due time and UTC offset. A mission’s `--max-checks` counts manager checks, so copying the monitor’s count can change the stopping point.
3. Start the mission and verify its folder, schedule, and stop conditions with `vapor mission show ID --json`. If the reply went missing, repeat the same start in the same session.
4. Once you verify the replacement, cancel the original watch with `vapor monitor rm mon-example`. Check `vapor monitor ls --all` and reconcile any lookup that started during the handoff.

## Options and limits

Durations accept positive integer segments with `s`, `m`, `h`, or `d` (such as `30s`, `10m`, `1h30m`, or `2d`, up to four segments).

| Rule | Default or limit |
| --- | --- |
| Poll or check interval (`--every`, `--in`) | Minimum `30s`, maximum `7d` (strictly under `7d` for recurring `--every` monitors with `--max-checks` above `1`). Default for `--github-run` is `1m`. |
| Recurring check count (`--max-checks`) | Default `24`, range `1` to `200`. Rejected with `--github-run`; `--in` accepts only `1`. |
| Lifetime (`--until`) | Default `24h` (raised to `interval + 1h` for single-check timers, or `2 * interval` for recurring timers and `--github-run`), capped at `7d`. Must exceed the interval for recurring timers, and at least match the interval for `--in` and `--github-run`. |
| Active monitors per session | Maximum `16`. Finish or remove one before registering another. |
| Field lengths | `--label` up to `64` chars, prompt up to `280` chars, `--note` up to `200` chars, `--key` `1` to `64` ASCII `[A-Za-z0-9._:-]` chars. |
| GitHub poll error backoff | Exponential backoff on any `gh` poll error, capped at `5m` (or the configured interval if longer) until expiry. `vapor monitor show` prints the latest error. |

Place flags before `--` if your prompt starts with a hyphen.

## How monitors behave across switches, restarts, and resets

- **Login and client switches.** Monitors attach to `VAPOR_SESSION_ID`, which stays the same across login switches and handoffs between Claude Code, Codex, Antigravity, and Grok Build. If a GitHub run completes during a switch, `vapord` re-resolves the live wrapper before queueing the wake line.
- **Busy sessions and duplicate suppression.** Wake lines use `main` delivery mode, so Vapor waits for an empty foreground prompt and never interrupts while you type or review an approval. While an earlier timer wake is queued or claimed in the inbox, `vapord` skips duplicates and keeps the remaining check count.
- **Paused missions.** For active mission worker sessions, monitor wakes follow the mission inbox pause rule. While the mission is paused or at its seven-day fuel limit, wakes wait until it resumes or the fuel limit clears.
- **Conversation resets and session exit.** When Vapor detects `/new` in Codex or Antigravity, or `/clear` in Claude Code, active monitors for that session stop. Stale prompts do not wake an unrelated conversation. When the session exits, `vapord` closes its remaining monitors.
- **Daemon restarts.** Monitors persist in SQLite. After `vapord` restarts, it waits up to 120 seconds for running wrappers to reconnect before closing monitors whose session never returned.

## Security and access scope

`vapord` never executes arbitrary shell commands supplied by a monitor. For `--github-run`, it invokes `gh api` against the validated host, repository, and numeric run ID with interactive prompts disabled and a 20-second timeout per poll.

A wrapped agent session can inspect, create, complete, and remove monitors only for itself. Outside a session, `vapor monitor ls` lists active monitors across this host (add `--all` for finished ones), and `--session <id>` scopes `ls` or names a live target session for `add`.
