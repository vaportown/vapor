# Watch a schedule or GitHub run across switches

Client-side timers, background shells, and in-session loops stop when a coding session switches logins, moves to another client at a usage limit, or restarts its wrapper. With `vapor monitor`, `vapord` stores the watch in local SQLite against your `VAPOR_SESSION_ID`. It polls GitHub Actions runs without calling a model and delivers a `Vapor:` wake prompt to whichever login or client runs your session next.

Use the [terminal installer](../README.md#install-by-hand) for the CLI and service. Keep `vapord` running. GitHub Actions watches also require an authenticated GitHub CLI (`gh`) where `vapord` can find it.

## Watch a GitHub Actions workflow run

Inside a Vapor session, register a workflow run by full HTTPS URL (including GitHub Enterprise hosts) or `owner/repo#id`. Add an optional next-step prompt that Vapor appends when the run completes.

```sh
vapor monitor add --github-run vaportown/vapor#52040951746 \
  --label "Release build" \
  --key release-build-52040951746 \
  "Verify the published assets and report any failed job."
```

To follow one attempt, use `owner/repo#123456@2` or a run URL ending in `/attempts/2` with matching builds of `vapor` and `vapord` from this source. An earlier attempt cannot complete this monitor. If the work needs an owner after the session ends, use a [mission wait](missions.md#wait-for-one-result-and-keep-other-work-moving).

Vapor prints the monitor ID and polling cadence.

```text
Watching Release build (mon-6b3074a8-93f687a1, polling every 1m, session vapor-73609-1798309313).
```

`vapord` polls `gh api repos/<owner>/<repo>/actions/runs/<id>` every minute by default (configurable with `--every`, minimum `30s`). Your session uses zero model tokens while waiting. When GitHub reports `status: "completed"`, `vapord` queues one wake line with the run conclusion (`success`, `failure`, `cancelled`, and so on) and your next-step prompt.

## Schedule a one-shot or recurring check

For work that `vapord` cannot poll directly, such as an Apple App Store Connect review page or a local staging server, register a timer monitor. Use `--every` for recurring checks or `--in` for a single wake. Timer monitors require a prompt describing what to check.

```sh
vapor monitor add --every 10m --max-checks 24 --until 12h \
  --label "Release review" \
  --key release-review \
  "Check the release page and report any status change."
```

Retry with the same `--key` to get the active monitor in this session. If you change the target, interval, lifetime, check limit, label, or prompt, Vapor keeps the original work. It reports the difference on stderr and exits successfully. With `--json`, stdout contains the active record. Otherwise stdout stays empty for a conflict. Use a different key to monitor both targets, or reuse the key after the original monitor finishes.

For API clients, the `X-Vapor-Monitor-Registration` response header on `POST /v1/monitors` distinguishes `created` (201), `replayed` (200), and `conflict` (200). Each response contains the active monitor.

On each recurring check before the final one, `vapord` reminds the session to run `vapor monitor done <id>` once the watched work finishes.

For a single reminder after a delay, use `--in`:

```sh
vapor monitor add --in 15m \
  --label "Deploy verify" \
  "Check error rates after the rollout."
```

## Inspect, complete, or remove monitors

Run these commands inside a Vapor session to manage its watches:

```sh
vapor monitor ls
vapor monitor show mon-6b3074a8-93f687a1
```

Use `done` to mark an active monitor completed once the watched work finishes, or `rm` to cancel it early:

```sh
vapor monitor done mon-6b3074a8-93f687a1 --note "Release approved"
vapor monitor rm mon-6b3074a8-93f687a1
```

Every subcommand accepts `--json` for machine-readable output. Pass `--all` to `vapor monitor ls` to include finished monitors. Outside a Vapor session, `vapor monitor ls` lists active monitors across all sessions on this host. Pass `--session <id>` to filter `ls` to one session, or to name a live target session for `vapor monitor add`.

## Choose the right watch

If you need to remember why a build matters, [track a request](work.md). A recorded wait keeps the next step visible. To wake a session when the build finishes, add a monitor in that session. Transferring a request leaves the monitor with the original session.

| Tool | Best for | Better than `vapor monitor` at |
| --- | --- | --- |
| `vapor monitor add --github-run` | Waiting on one GitHub Actions workflow run inside a live session across switches | Baseline |
| `vapor monitor add --every` or `--in` | Periodic checks of external UIs, browser tabs, or delayed follow-ups in one session | Baseline |
| [`vapor land --no-merge`](landing.md) | Watching every required check on a GitHub pull request, with optional auto-merge after review | Tracking commit updates, review state, merge queues, and auto-merge withdrawal |
| [`vapor prs track`](session-messaging-and-pr-shepherd.md) | Following an open pull request over days or triggering follow-up work after an upstream merge | Surviving after the original session closes |
| [`@mission` / `vapor mission create`](missions.md) | Ongoing multi-session work with its own manager, worker branches, and fuel cap | Running work after you close the original session or across multiple workers |
| Claude Code `/loop`, `Monitor` tool, or `gh run watch` | Quick polling in a single client without Vapor, or streaming arbitrary stdout and WebSocket events | Running arbitrary local stream commands or needing zero Vapor setup |
| Cloud scheduled workflows (such as Claude Code `/schedule`) | Recurring repository checks that must run while your laptop is closed | Running on provider cloud infrastructure when your machine is offline |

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

- **Login and client switches.** Monitors attach to `VAPOR_SESSION_ID`, which stays the same across login switches and handoffs between Claude Code, Codex, and Antigravity. If a GitHub run completes during a switch, `vapord` re-resolves the live wrapper before queueing the wake line.
- **Busy sessions and duplicate suppression.** Wake lines use `main` delivery mode, so Vapor waits for an empty foreground prompt and never interrupts while you type or review an approval. While an earlier timer wake is queued or claimed in the inbox, `vapord` skips duplicates and keeps the remaining check count.
- **Paused missions.** For active mission worker sessions, monitor wakes follow the mission inbox pause rule. While the mission is paused or at its seven-day fuel limit, wakes wait until it resumes or the fuel limit clears.
- **Conversation resets and session exit.** When Vapor detects `/new` in Codex or Antigravity, or `/clear` in Claude Code, active monitors for that session stop. Stale prompts do not wake an unrelated conversation. When the session exits, `vapord` closes its remaining monitors.
- **Daemon restarts.** Monitors persist in SQLite. After `vapord` restarts, it waits up to 120 seconds for running wrappers to reconnect before closing monitors whose session never returned.

## Security and access scope

`vapord` never executes arbitrary shell commands supplied by a monitor. For `--github-run`, it invokes `gh api` against the validated host, repository, and numeric run ID with interactive prompts disabled and a 20-second timeout per poll.

A wrapped agent session can inspect, create, complete, and remove monitors only for itself. Outside a session, `vapor monitor ls` lists active monitors across this host (add `--all` for finished ones), and `--session <id>` scopes `ls` or names a live target session for `add`.
