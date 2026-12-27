# Watch a schedule or GitHub run across switches

Client-side timers, background shells, and in-session loops stop when a coding agent switches to another client at a usage limit or exits before a build finishes. With `vapor monitor`, `vapord` stores the watch in local SQLite against your `VAPOR_SESSION_ID`, polls GitHub Actions runs without calling a model, and delivers a `Vapor:` wake prompt to whichever login or client runs your session next.

Requires Vapor 0.8.13 or later with `vapord` running. GitHub Actions watches also require an authenticated GitHub CLI (`gh`) where `vapord` can find it.

## Watch a GitHub Actions workflow run

Inside a Vapor session, register a workflow run by full HTTPS URL (including GitHub Enterprise hosts) or `owner/repo#id`. Add an optional next-step prompt that Vapor appends when the run completes.

```sh
vapor monitor add --github-run vaportown/vapor#52040951746 \
  --label "Release build" \
  --key release-build-52040951746 \
  "Verify the published assets and report any failed job."
```

Vapor prints the monitor ID and polling cadence:

```text
Watching Release build (mon-6b3074a8-93f687a1, polling every 1m, session vapor-73609-1798309313).
```

`vapord` polls `gh api repos/<owner>/<repo>/actions/runs/<id>` every minute by default (configurable with `--every`, minimum `30s`). Your session uses zero model tokens while waiting. When GitHub reports `status: "completed"`, `vapord` queues one wake line with the run conclusion (`success`, `failure`, `cancelled`, and so on) and your next-step prompt.

## Schedule a one-shot or recurring check

For work that `vapord` cannot poll directly, such as an Apple App Store Connect review page or a local staging server, register a timer monitor. Use `--every` for recurring checks or `--in` for a single wake.

```sh
vapor monitor add --every 10m --max-checks 24 --until 12h \
  --label "Release review" \
  --key release-review \
  "Check the release page and report any status change."
```

Pass `--key` so retrying the command after a lost reply or switch returns the existing active monitor instead of creating a duplicate. On each recurring check before the final one, `vapord` reminds the session to run `vapor monitor done <id>` once the watched work finishes.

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
vapor monitor done mon-6b3074a8-93f687a1 --note "Release approved"
vapor monitor rm mon-6b3074a8-93f687a1
```

Every subcommand accepts `--json` for machine-readable output. From a terminal outside a Vapor session, pass `--session <id>` to add or filter watches for one live session, or `vapor monitor ls --all` to list finished and active monitors across sessions on this host.

## Choose the right watch

Different watches solve different jobs. Pick the narrowest tool that fits your workflow:

| Tool | Best for | Better than `vapor monitor` at |
| --- | --- | --- |
| `vapor monitor add --github-run` | Waiting on one GitHub Actions workflow run inside a live session across switches | Baseline |
| `vapor monitor add --every` or `--in` | Periodic checks of external UIs, browser tabs, or delayed follow-ups in one session | Baseline |
| [`vapor land --no-merge`](landing.md) | Watching every required check on a GitHub pull request, with optional auto-merge after review | Tracking commit updates, review state, merge queues, and auto-merge withdrawal |
| [`vapor prs track`](session-messaging-and-pr-shepherd.md) | Following an open pull request over days or triggering follow-up work after an upstream merge | Surviving after the original session closes |
| [`@mission`](missions.md) | Ongoing multi-session work with its own manager, worker branches, and fuel cap | Running work after you close the original session or across multiple workers |
| Claude Code `/loop`, `Monitor` tool, or `gh run watch` | Quick polling in a single client without Vapor, or streaming arbitrary stdout and WebSocket events | Running arbitrary local stream commands or needing zero Vapor setup |
| Cloud scheduled workflows (such as Claude Code `/schedule`) | Recurring repository checks that must run while your laptop is closed | Running on provider cloud infrastructure when your machine is offline |

## Options and limits

Durations accept positive integer segments with `s`, `m`, `h`, or `d` (such as `30s`, `10m`, `1h30m`, or `2d`, up to four segments).

| Rule | Default or limit |
| --- | --- |
| Poll or check interval (`--every`, `--in`) | Minimum `30s`, maximum `7d`. Default for `--github-run` is `1m`. |
| Recurring check count (`--max-checks`) | Default `24`, range `1` to `200`. Not allowed with `--github-run` or `--in` (other than `1`). |
| Lifetime (`--until`) | Default `24h` (or at least `interval + 1h` for `--in` and `2 * interval` for recurring watches), maximum `7d`. |
| Active monitors per session | Maximum `16`. Finish or remove one before registering another. |
| Field lengths | `--label` up to `64` chars, prompt up to `280` chars, `--note` up to `200` chars, `--key` `1` to `64` ASCII `[A-Za-z0-9._:-]` chars. |
| Transient GitHub poll backoff | Exponential backoff from the configured interval up to `5m` until the monitor expires. |

Place flags before `--` if your prompt starts with a hyphen.

## How monitors behave across switches, restarts, and resets

- **Login and client switches.** Monitors attach to `VAPOR_SESSION_ID`, which stays the same across in-place login switches and cross-client handoffs between Claude Code, Codex, and Antigravity. If a GitHub run completes while a switch is in progress, `vapord` re-resolves the live wrapper before queueing the wake line.
- **Busy sessions and duplicate suppression.** Wake lines enter the session inbox in `main` delivery mode, so Vapor waits for an empty foreground prompt and never interrupts while you are typing or answering an approval. While an earlier timer wake is still queued or claimed in the inbox, `vapord` skips queueing duplicates and preserves the remaining check count.
- **Paused missions.** Inside a mission session, monitor wakes follow the mission inbox pause rule: while a mission is paused or at its seven-day fuel limit, wakes wait and arrive once the mission resumes.
- **Conversation resets and session exit.** When Vapor detects `/new` in Codex or Antigravity, or `/clear` in Claude Code, active monitors for that session are cancelled so stale prompts do not wake an unrelated conversation. When the session exits, `vapord` closes its remaining monitors.
- **Daemon restarts.** Monitors persist in SQLite. After `vapord` restarts, it waits up to 120 seconds for running wrappers to reconnect before closing monitors whose session never returned.

## Security and access scope

`vapord` never executes arbitrary shell commands supplied by a monitor. For `--github-run`, it invokes `gh api` against the validated host, repository, and numeric run ID with interactive prompts disabled and a 20-second timeout per poll.

A wrapped agent session can inspect, create, complete, and remove monitors only for itself. Calls from a terminal outside a session can target any live session on the local host with `--session <id>` or inspect all sessions with `vapor monitor ls --all`.
