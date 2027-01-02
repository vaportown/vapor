# Follow a mission

Start a mission when you want a result even if you close the conversation. A mission can keep using your logins on this computer. If closing the conversation should end the check, use a [monitor](monitors.md).

You or an agent in a regular Vapor session can start a mission from the project folder. First check for the same work, then preview the brief.

```sh
vapor mission list
vapor mission create "Check the tutorial examples and report failures." --until-done --preview
```

Verify the folder and replace `--preview` with `--json` to start. Use the returned `id` with `vapor mission show` to check progress. If the reply is lost, repeat the command from the same session. Vapor returns the same mission for the same brief, folder, and key. To start a separate copy, add `--key second`. Use `--folder PATH` to choose another folder or `-` to read a brief from standard input.

If you [track a request](work.md), creating a mission leaves that request with its session until you [transfer it](work.md#change-who-follows-up).

The log records which session started the mission. You and its own chat can change it. The session that started it cannot change its settings, and mission workers and chats cannot start another mission. The chat and manager read the full brief, so keep credentials out of it. Vapor rejects an agent's brief if it detects a possible secret.

Ask your agent to “Start a mission in this project to check the tutorial examples and report failures. Give me the mission ID.”

To start one on screen, run `vapor` in a Rex pane. At the prompt, press Tab and choose **Mission**. Check the folder, write the brief, and press Enter.

```sh
vapor mission list
vapor mission show "Tutorial" --log 5
```

Replace `Tutorial` with the title or ID from the list. Add `--json` to either command to inspect the result from a script. Use `vapor mission list --all` to include archived missions.

## Choose what wakes the mission

Suppose a beta build is waiting for review. Ask your agent to “Check build 42 every six hours until approval. Report changes for up to six days. Leave submissions to me.”

In this example the project supplies a read-only command, `./beta-status 42`. Substitute your own command and build number. In a Git project, make sure the command is in the commit the worker checks out. Use matching builds of `vapor` and `vapord` from this source.

```sh
vapor mission create "Run ./beta-status 42. Report changes or access errors. Finish only when the review says approved. Never submit a build." \
  --every 6h --for 6d --until-done --preview
```

Look for a 21,600-second interval. A worker fetches fresh status on each run. A successful lookup can return “pending.” With `--until-done`, the result wakes the manager to check whether the brief is met. If the review is pending at six days, Vapor pauses new assignments and reports progress.

The preview flags a deadline before the first wake and lists required checks that need a person. For a GitHub run, it prints a read-only command to test access. Verify the worker can use the project and services it needs. Keep credentials out of the brief. Remove `--preview` to start. If you’re [replacing a monitor](monitors.md#move-a-check-to-a-mission), preserve its next check and remaining time.

| What you want | What to use | Who decides |
| --- | --- | --- |
| Finish a build or investigation | `--until-done` | The manager checks the work and any required evidence. |
| Check a service every hour | `--every 1h` | A worker runs the brief each time. Omit fuel limits for checks that must run whenever a login has room. |
| Assign work only when the log or files show a change | `--every 6h --judge` | A manager checks at low effort on Sonnet or Sol. Use `--judge-model sol --judge-effort medium` to choose. |
| Report one workflow result after you leave | `--github-run owner/repo#123456 --notify-only` | Vapor checks GitHub and reports the conclusion without a model turn. Omit `--notify-only` to have the manager decide what to do next. |
| Improve something when capacity permits | `--target 500 --limit 650 --flex 6h` | Vapor can defer starts for up to six hours when the forecast is high. A spent allowance or unavailable login can keep work waiting longer. |

For a fixed daily start, combine `--every 1d` with `--next` and a future timestamp including its UTC offset. Intervals use elapsed time. Missed runs count as one, and a scheduled worker that is busy skips its next run. A scheduled judgment reads the evidence available to the manager. When a check must fetch a new observation, use a named source or assign the check to a worker. The GitHub trigger uses the local `gh` login for github.com and backs off on poll errors.

### Use spare weekly quota

Run `vapor mission list --summary` to find scalable missions. Open a mission to see the manager’s proposal status and how ordinary usage affects extra starts. Use matching builds of `vapor` and `vapord` from this source.

| What you see | What Vapor can do |
| --- | --- |
| The manager can propose work | Open findings or repeated assignments suggest another task could help. This label alone starts nothing. |
| The manager offered tasks | The manager can offer several independent tasks at each review. The next review replaces unused offers. Each offer expires within a day. |
| Workers have spare weekly usage | The mission shows how many extra workers have started and how many offers remain. A worker can finish its task if demand rises. |

For example, a manager can offer to test different saved cases against the same baseline. Give each worker a separate case and a clear stopping point. Keep external reads on schedule. A mission with one worker can make an earlier pass when the worker finishes. With separate checkouts and room under the mission’s worker limit, Vapor can run tasks in parallel.

Vapor has no fixed total for extra workers across missions. Several workers can share a subscription. Each mission still sets its own limit for ordinary and extra workers together. The default is four workers. Check `max_workers` with `vapor mission show ID --json`. To allow up to eight workers on one mission, run `vapor mission edit ID --workers 8` in your terminal. The range is 1 to 16. Raising the limit alone starts nothing.

Vapor checks for spare usage throughout the week. Regular sessions and scheduled work go first. Each start needs all of the following.

- The overall forecast and the client forecast both predict unused quota. The selected login must also have quota left at its own reset. Vapor uses the faster of its recent and usual spending rates.
- The login has room under its weekly limit and any five-hour or model limits. A weekly limit alone suffices only when the provider confirms that plan. The subscription must include the chosen model. Vapor cannot substitute a paid or separate login.
- The machine has spare processor time and memory. The mission has a free slot, a suitable checkout and fuel. Pauses and requests for your input take priority.

Vapor estimates what each extra worker will use. It counts reservations across missions, including workers that are starting. If the cost estimate rises, Vapor checks that all the workers still fit before starting another. Completed work counts until a newer usage reading arrives. A larger surplus supports more workers and shorter waits between starts. If regular work could use the balance or the readings go stale, extra starts stop.

Run `vapor settings mission-scaling` to check the switch. It defaults to on after you confirm Settings. In your own terminal, run `vapor settings mission-scaling off` to stop extra starts or `vapor settings mission-scaling on` to allow them again. Your regular schedule stays in place.

### Wait for one result and keep other work moving

The second attempt of a GitHub Actions run is in flight. You want its result, and you want someone to check the examples whenever the guide changes. In the project folder, preview both requests with matching builds of `vapor` and `vapord` from this source.

```sh
vapor mission create "Review attempt 2 and check the examples when the guide changes." \
  --wait 'build=github_run:owner/repo#42@2' --watch guide=file:README.md \
  --watch publish=signal --for 5d --preview
```

Replace the repository and run ID. Check the plan, the project folder, and access to the run. The preview runs no observers. Remove `--preview` to start. Use the returned ID for `ID` below. A mission with an initial wait or watch can wait without a model turn. A scheduled judgment or worker can run alongside those rules.

- **Wait once** for attempt 2 of run 42. A result for attempt 1 cannot satisfy that wait. The manager sees the conclusion, including a failure. Check the log for the result after the wait disappears.
- **Watch repeatedly** for changes to the contents of `README.md`. The first reading sets the baseline. If the file disappears and returns between polls, the observer can miss it.
- **Send a signal** from a local process when the upload finishes. Give each delivery a key. Reuse it on retry. Vapor remembers the last 128 keys per source. Several deliveries before a check can wake the manager once.

```sh
vapor mission signal publish --mission ID --key upload-42
vapor mission show ID --log 12 --json
```

Inspect `plan.watches.sources` for the approved inputs, `progress.watches.rules` for pending work and readings, and `progress.watches.objectives` for evidence and next steps. Add `--source room=capacity` at creation to let the manager include spare capacity in a rule later. A source on its own adds no rule. The manager, the mission chat, and you can change the rules. A worker can signal its own mission. The session that started the mission has no additional control.

If you rerun the same workflow, replace the wait with one for attempt 3. Reuse the rule key to supersede the earlier wait. A late observation from the previous rule cannot satisfy the new one.

```sh
vapor mission wait build --mission ID --any build@3 --after 30m --reason "Inspect the rerun."
vapor mission track docs --mission ID --state working --evidence "Found two changed examples." --next "Run both."
```

Here `--after 30m` wakes the manager on timeout if the result has yet to arrive. To cancel the wait early and leave the file watch in place, run `vapor mission cancel build --mission ID`. A timer needs only `--after`. Use `watch` in place of `wait` to keep a rule after a match. To change the inputs, use `edit ID --replace-plan` from your terminal and supply the complete plan. Changing the set of sources or moving the mission to a different folder requires a fresh look at the inputs.

Track each objective as `open`, `working`, `blocked`, `uncertain`, `done`, or `dropped`. Provide evidence each time and a next action for unfinished work. Mark only the affected objective as `blocked`. The manager investigates it and keeps independent work moving. When an objective is blocked, uncertain, or has gone two reviews without new evidence, Vapor limits the manager’s next requested interval to one day. If the mission is already waiting for an external observation before its first turn, a match or timeout can start that review sooner. Polls and later edits cannot postpone it. Choose **Check now** to request an immediate review. Worker schedules stay in place. Limits and pauses still apply. If a publish command loses its reply, record it as uncertain and check the destination before retrying. A pending wait or unfinished objective keeps the mission open. Add `--maintain` at creation to keep watching after a repair. Choose `--until-done` for a finite outcome. Both modes respect a report deadline and any fuel limit.

### Combine evidence and set time bounds

Suppose a service sends a heartbeat through a local job. You want a wake after ten minutes of silence, with a separate check for a growing queue when a login is free. Preview this JSON plan from your terminal.

```sh
vapor mission create "Check the queue and restore the heartbeat. Report every repair." \
  --maintain --watches - --preview <<'JSON'
{
  "sources": {
    "beat": {"kind": "signal"},
    "queue": {"kind": "directory", "target": "jobs", "test": "ge", "value": "20"},
    "room": {"kind": "capacity"}
  },
  "watch": [
    {"key": "silent", "any": ["beat"], "absent_secs": 600},
    {"key": "drain", "all": ["queue", "room"], "for_secs": 120, "cooldown_secs": 1800}
  ]
}
JSON
```

After starting, send `vapor mission signal beat --mission ID --key tick-1` for the first heartbeat. Change the key for each new beat. If the queue has 20 visible entries but there is no spare login, the second rule waits. Once both conditions hold for two minutes of observations, the rule can fire. It needs a new match to fire again.

| Rule option | What it controls |
| --- | --- |
| `--any A,B`, `--all C,D` | At least one of A or B, together with both C and D. Omit either group when you only need the other. |
| `--every 2m` | Time between samples of this rule. The default is one minute. |
| `--for 5m` | How long a match must hold across samples. On `create`, `--for` sets the mission report deadline. |
| `--absent 10m` | Wake on a missed heartbeat. An unavailable reading breaks the evidence of silence. |
| `--debounce 2m`, `--cooldown 1h` | Wait for values to settle, or put space between wakes. |
| `--after 1h`, `--until TIME` | Set a timer or a fallback wake, or expire a rule at an RFC3339 time. Neither timeout nor expiry counts as a successful observation. |

Use whole seconds for the JSON fields `every_secs`, `for_secs`, `absent_secs`, `debounce_secs`, `cooldown_secs`, and `after_secs`. Set `until` to Unix time in seconds. Durations run from one minute to 366 days. The plan accepts up to 32 sources, 16 rules, and eight distinct inputs per rule. Use names up to 48 characters, starting with a letter or digit and continuing with letters, digits, dots, underscores, or hyphens.

### Choose the observation

JSON sources default to `"test": "ready"`. Set `"test": "changed"` to compare versions. The short `--watch` form uses changes for files, directories, Git refs, pull requests, releases, Field, Work, landings, sessions, and missions. Both `--wait` and `--source` use readiness. Signals, capacity, calendars, and events accept only `ready`. To compare an observed value, use `eq` or `ne` and a string `value`. Numbers also support `gt`, `ge`, `lt`, and `le` on directory counts, idle seconds, Field decision numbers, scripts, and HTTPS responses.

| Source | Target and reading |
| --- | --- |
| `github_run`, `pull_request`, `release` | Use the service’s GitHub CLI login for github.com. A run like `owner/repo#42@2` is ready when complete. Omit the attempt to follow the run. A pull request like `owner/repo#7` is ready when closed or merged. Watch the latest release of `owner/repo` or specify `owner/repo@tag`. |
| `file`, `directory`, `git` | Give a relative path or Git ref such as `HEAD`. Files report presence and compare up to 1 MiB for changes. Directories compare immediate entry names, up to 4,096 entries. Avoid hidden paths and symlinks. |
| `field`, `work`, `landing` | Give a Field topic, `check:ID`, a Work number, or a tracked `owner/repo#7` landing. Readiness means a decision exists, the last recorded replay passed, the request finished, or the pull request merged. Use [required checks](#require-a-passing-test-before-a-mission-finishes) to verify current inputs before accepting completion. |
| `signal`, `capacity`, `calendar` | Leave the target out for a signal or spare login. Use `daily@09:00` or `weekdays@09:00` for a time on the service machine’s local clock. |
| `session`, `idle`, `mission` | Give a session or another mission ID in the same project. Observe exit, idle time, or completion. |
| `event` | Give a local event type such as `session.ended`, optionally followed by `@kind/id`. The first check starts at the end of the retained log. A gap in the log yields an unknown reading. |
| `http` | Give a public HTTPS URL without credentials, query, or fragment. Compare the status code, or use a JSON `pointer` such as `/queue/size` for a scalar from a successful response up to 64 KiB. Vapor follows no redirects. |
| `command` | Give the path to a project script of up to 64 KiB and its lowercase `sha256` digest. The script must exit successfully and print one short value. A changed script yields an unknown reading. |

Set up `http`, `command`, `event`, `session`, `idle`, and `mission` from your own terminal. Keep secrets out of targets, comparisons, evidence, and signals. Review every command and its dependencies first. A creation preview checks the script’s bytes against its digest without running it. Vapor runs the verified script bytes under `/bin/sh` with your user permissions in the project directory. A digest pins the script alone. Use a read-only probe that is safe to repeat, including after a crash.

Behind a [proxy](harness-sign-in.md#when-the-service-needs-a-proxy), an HTTPS check still needs local DNS. Vapor asks the proxy to connect to the public address it checked, then verifies the certificate for the original name. A proxy that requires a domain name for the tunnel can refuse this request. A script you approved by digest receives the proxy settings and exclusions. Vapor stops the check if those settings include credentials or fail validation.

For a script or JSON scalar, readiness accepts `true`, `ready`, `ok`, `success`, `done`, `healthy`, or a nonzero number. If an HTTPS or script failure leaves the condition unknown, `vapor mission show ID` names a failed source and gives the reason. Use `--json` to inspect each observation and its failure count. A Git or command timeout leaves the result unknown. Three consecutive incomplete readings prompt the manager to investigate. The mission can keep working on other objectives while it waits.

### Get a report after five days

```sh
vapor mission create "Compare the two parsers on our test corpus. Record failures, small inputs that reproduce them, and remaining gaps." --for 5d --json
```

At the deadline Vapor stops issuing assignments and posts the last status, worker count, and required check status. Running turns can finish. A report makes no claim that the work passed. With `--until-done`, the mission can finish earlier.

To continue without another report deadline, choose **Resume past report** in Missions. You can also run `vapor mission show ID` and copy its `vapor mission resume ID --after-report REVISION` command into your own terminal. This keeps the brief, schedule, watches, checks, and other limits. If the mission changes, read it again before resuming. Only you can remove the deadline.

With `--until-done`, add `--until` or `--max-checks` if you want Vapor to ask whether to extend unfinished work. The latter counts manager checks that leave the brief unfinished. One check can review several worker results, and a problem can trigger another check between runs. If you leave the question unanswered, Vapor ends the mission as failed.

Inspect `plan` and `progress` with `vapor mission show ID --json`. The next scheduler check is `check_at`. Read `progress.wake.reason` for the last wake, `progress.look_at` for the manager’s next review, `progress.retry_at` for a manager retry, and `progress.worker_retries` for failed workers. Read `progress.pace` for the forecast, reservations, allowance, and reason for a delay. Use `--log 12` to read the last twelve entries.

From your terminal, `vapor mission edit ID --replace-plan --for 2d` replaces all judgment, GitHub, watch, wait, maintenance, report, and pacing options with a two-day window. Repeat any of those options you want to keep. The schedule and hard limit have separate controls. Use `--every off` to remove a schedule. Resume a paused mission after replacing an expired window.

Before installing an older version, pause missions with these options or intervals longer than eight days. Older services can deliver queued messages or start an early review without observing the new conditions.

## Find unfinished work with Vapor Shepherd

Suppose you close a Rex pane after an agent edits a file. To find the checkout, run a sweep from the project folder. Use a project you trust.

```sh
vapor shepherd sweep --dir .
```

Look for `closed_in_rex_with_work`. The report names the session, folder, and signs of unfinished work. If another live session shares that checkout, Shepherd leaves those changes out of the closed session’s report. To inspect a known checkout directly, run `git status --short` there.

Shepherd disables Git file monitors and clean filters during inspection. In a partial sweep, check `summary.worktrees_skipped` for folders left out at the time or count limit. `summary.worktrees_unreadable` counts failed inspections. Older daemons omit `worktrees_skipped` and include skipped checks in `worktrees_unreadable`. A missing inspection cannot tell you whether a worktree is safe to remove.

By default, a sweep uses local records and Git. It starts no agent, reopens no pane, and changes no branch. Run `vapor shepherd sweep --json` for the whole computer. Check `unknowns` and `summary.truncated` before relying on an empty list. For example, while Rex is disconnected, Shepherd can’t tell which panes are missing. Check changes inside Git submodules separately.

By default, Shepherd looks back seven days for ended sessions and uses 30 minutes for a stalled wait. Use `--since all` to include older records, `--stale 1h` to allow a longer wait, or `--no-missions` to skip mission work. The report also covers tracked pull requests and [landings](landing.md). Check the current branch and review before acting.

### Find a PR you opened outside Vapor

You opened a draft in the browser and the session that worked on it ended. Include open PRs authored by the GitHub.com account signed in through `gh` on this computer.

```sh
vapor shepherd sweep --github --json
```

Read `github.review`. After 48 hours without an update on GitHub, a PR can appear here even if you never registered it. `session_ended` means a local session tied to that commit ended. `unknown` means Vapor could not confirm who has it. Verify any `last_signal` on GitHub. It comes from a local check or reminder for that commit. Check for another owner, a newer commit, or a replacement before acting. A draft can be intentional. The sweep leaves PRs, watches, and reminders unchanged.

The counts separate archived repositories, PRs labeled `hold`, work linked to a session, mission, open request, or watch, and recent updates. Check stalled landings separately. Use a whole-computer sweep for this account check. Combining `--github` with `--dir` or `--no-missions` fails. If GitHub is unavailable, a page is incomplete, or the account has over 2,000 open PRs, look for `github` in `unknowns`. The local results remain available.

### Choose scheduled health checks

Setup selects **Run Vapor Shepherd**. Turn it off before choosing **Keep these** if you only want manual sweeps. If you run `vapor settings shepherd off` before setup, Vapor saves that choice.

The default mission queues a low-effort worker when you confirm and every two hours after that. It checks Vapor, login health, disk space, and unfinished work, then writes to the mission log. Its brief asks the worker to check up to five PRs per run and record the next one. You can preview the brief with `vapor shepherd mission`. An update preserves your saved brief. The worker and manager use your login allowance.

Outside an agent session, inspect the setting and list your missions.

```sh
vapor settings shepherd
vapor mission list
```

Open Shepherd under **Missions** to read its log. Run `vapor settings shepherd off` to pause all active Shepherd missions. Turning it on reuses an active mission or resumes one paused mission, keeping edits to the brief. If you want a separate schedule for a folder, preview it there with `vapor shepherd mission`. Add `--enable` to start it. Repeating that command preserves a pause.

### Check disk space before a build

For a build that needs 2 GiB of scratch space, check whether the volume would have 10 GiB left. This works without the service.

```sh
vapor shepherd check --scratch 2GiB --reserve 10GiB --dir .
```

A successful check reserves no space. The optional disk watch starts off. Outside an agent session, run `vapor shepherd status` to inspect it. The command `vapor shepherd pause` stops the disk watch only. Use [Settings](settings.md) to pause scheduled checks.

## Look over your missions

When Home opens, missions that need you come first, followed by missions at work, missions in order of their next check, and paused missions.

```text
❖ MISSIONS · 3 active                        8 archived
  ● Tutorial                          guide Cld working
    The first example runs again.          check in 20m
  ○ New issues each day                  api Cdx Thu 9a
    Six answered today, none left.
  ○ Package updates                      api Agy Mon 9a
    Eleven updates merged.
```

Scroll **Missions** without moving **Sessions**. New missions join the end of the list. A mission that needs you moves up until you answer. Other missions keep their places when reports arrive or the next check changes. Each card shows the title, the latest update, and what the mission does or when Vapor checks it next. The title and update can each wrap to a second line. The native Mac and Linux overview lists missions in the same order, with the current update and the next check when one is scheduled.

The project name sits beside the client icon. A text terminal shows `Cld` for Claude Code, `Cdx` for Codex, `Agy` for Antigravity, `Grk` for Grok Build, or `Opn` for OpenCode. If open workers use different clients, the card omits the icon or abbreviation. When no workers are open, the card uses the chat’s client if available. Once a mission reaches 80% of [its limit](#see-what-a-mission-used), the card shows the percentage used.

A mission can meet its brief and keep checking. Look for the next check. With `--until-done`, scheduled checks stop and the report stays in **Missions**. You can leave it there. Vapor clears earlier requests to archive completed briefs and keeps the tabs open. A pause at report time can leave work unfinished.

If the mission needs a decision, select **Review request** or press Ctrl+G in its details. You can answer a question or review a proposed edit even after checks stop. The terminal offers **Archive** again after you answer.

While a mission waits, **landing** means an idle session has a live pull request watch. **Manager follow-up** means the remaining objectives need investigation or verification and no worker is handling them. A scheduled time tells you when Vapor checks again. A question or work in progress takes priority.

When a check fails and someone reruns it, the mission log shows the latest result. For example, the retry can pass while another check waits for approval. The original watch still cannot request a merge for that commit and base. The manager verifies the pull request and its next step.

A worker can finish between manager turns. The list shows the latest result or points to a problem in the log. Details keep the latest unread result and problem in log order. One worker’s result can leave another worker’s problem unresolved. Open the mission to compare the report with the manager’s summary. A report describes what happened at that point. It cannot mark the brief complete or restart a paused mission.

In the desktop overview on macOS or Linux, choose **Go to**, then **Missions**. You can compare both reports with the manager’s earlier status, see which objectives still need work and check when the manager last reviewed them. Open **Needs you** to read a request.

On a Mac, open **Mission checks** from the menu bar to see that evidence alongside the required checks you pinned. Choose **Open in Rex** for the full mission. The window lists only missions with pinned checks.

If a warning needs the space, the row keeps the warning and you can read the new report in the details. In JSON, `summary.status_first` tells you when a warning takes priority. A completed brief can still show fresh results while checks continue.

Check **Manager review** for the last answer Vapor accepted on the current brief. A later report or a schedule change can update the mission without another review. If the log has a gap, Vapor warns you and withholds unread reports until it can check the missing history.

The manager has 240 characters for a routine headline. The log keeps up to 2,000 characters of a longer update, even when the headline stays the same. Use `vapor mission show ID --log 20` to read past a cut-off headline.

Use `--summary` to read across missions. In JSON it includes a short `headline` and leaves out briefs, worker assignments, and the full findings. Omit `--summary` for the full records. Add `--all` to include archives.

```sh
vapor mission list --summary
vapor mission list --all --summary --json
vapor mission show ID --log 20 --json
```

Replace `ID` with the mission ID. Check `status` for scheduling and `state` for what is happening. The optional `summary.activity` explains a wait. When `summary.latest` is present, its `seq`, `at`, `by`, and `kind` identify the log entry. Its `text` gives a short excerpt or a reference. A newer report can replace it. It disappears when the manager reads it. Requesting fewer log lines leaves the summary unchanged.

- `summary.earlier` gives the most recent unread report of the other kind in the same scope. Use `read_through` for the manager’s continuous reading position. The manager can also read individual entries beyond it.
- `summary.review` gives the time (`at`), `brief_revision`, `headline`, and `read_through` at the last accepted review of this brief. Its optional `seq` points to the manager’s note. A repeated headline can have a new review time without a new note. An older service can lack this record.
- When `summary.incomplete` is true, the absence of a report tells you nothing about progress. Check the log before acting.
- `summary.objectives` counts the objectives the manager still tracks. `waiting` and `uncertain` count parts of `remaining`. The recorded `step` gives priority to checking uncertain effects. Compare its `evidence` and `changed_at` with `next`. Two manager checks with unchanged evidence prompt a follow-up. The counts can change as the manager retires completed objectives. They measure neither lifetime output nor percentage complete.
- `pause` records a known reason such as `report` or `complete`. A missing reason gives no evidence about who paused the mission. Check `open_request` separately. Answering a question leaves the schedule paused.

Before changing a brief, save the evidence and put unfinished work in the new brief. Vapor clears the previous review, headline, and objectives. It discards changes to watch rules and waits made since the plan was saved. Rules in the saved plan start again, including one-time waits that already fired. The mission log keeps the history. Changing only the title preserves the review, objectives, and current rules.

Tap a mission or select it with the arrow keys and press Enter to read its brief, workers, and latest log entries. The details fill the pane below 92 columns, replace the grids at 92 through 218 columns, and open in the middle from 219 columns. Choose **Open chat** to talk to the manager. You can also choose **Pause**, **Check now**, or **Archive**. Press Esc to return to the list.

## Follow a finding from report to repair

A completed audit can leave repairs unassigned. Open the report to see up to two unassigned findings, highest priority first. Choose **Open chat** to discuss which repairs to make. In `vapor mission show REPORT_ID --json`, `state` can be `done` while the schedule’s `status` is `paused`. Check `findings` for the work that remains.

Run `vapor mission repairs` to see open and unassigned P0 and P1 findings across missions. Each confirmed handoff appears once, even when both missions are active. Use `--summary` for totals by priority and `--all` to include archives. In `--summary --json`, `counts.p1.pending` sums `unassigned`, `owned`, and `unconfirmed`. The `needs_review` count includes pending items with an alert or stalled progress. With `--json`, read `incomplete` for mission IDs where the history, finding counts, or acceptance records need checking. A route can name a destination while the owner is still empty. If you see `unconfirmed_owner`, check both records before assigning work again.

Use `vapor mission list --summary --json` to see how many urgent findings still need an owner. The `repairs` counts separate unassigned, open, verified, and deferred work by priority. The `needs_review` count overlaps open and unassigned work. Both missions can show the same finding. Count it once in the original report.

For example, record a failed upload in the audit. If a second mission has permission to fix it, accept the finding there. Replace both IDs with the ones from `vapor mission list`.

```sh
vapor mission finding retry --mission REPORT_ID --priority P1 --title "Duplicate upload" \
  --state reported --detail "Replay a lost reply."
vapor mission take retry --from REPORT_ID --mission REPAIR_ID
vapor mission show REPORT_ID
```

### Send recurring reports to a repair mission

You can let two active missions share matching findings across folders. Check that the receiving brief covers the repairs. From your terminal, replace both IDs and preview the keys that start with `upload-`.

```sh
vapor mission route --from REPORT_ID --to REPAIR_ID --prefix upload-
```

The preview lists eligible findings and any that need attention. To accept current and future matches, add `--accept`. Use `--all` in place of `--prefix upload-` only if the repair brief covers every P0 and P1 in this report.

```sh
vapor mission route --from REPORT_ID --to REPAIR_ID --prefix upload- --accept
vapor mission show REPORT_ID --json
vapor mission show REPAIR_ID --json
```

Vapor copies the key, priority, title, and detail. Both missions record acceptance together. The original review deadline follows the work, including when you transfer it. Each mission keeps its brief and folder. A route grants no extra permission to read files or merge changes. The receiving manager decides how to proceed. The report’s manager sees the current disposition, stage, and alert in its next review. The owner’s evidence and PR link stay out of that update.

Only unassigned P0 and P1 findings qualify. A continuing mission can finish a pass and accept new work later. A paused mission or one finishing under `--until-done` accepts nothing automatically. An existing key in the receiving mission or a full list leaves that finding with the report. Each mission can keep 128 findings. The report stays open while matching keys await acceptance. You can set up to 16 routes with separate prefixes on one report. If a brief changes, check both scopes and accept again. Use `--remove` with the same IDs and prefix to stop future handoffs. Existing owners keep their work.

**Ask your agent** · “Check the report and repair briefs. Run a preview. Show me which urgent keys the repair mission can accept and any differences in scope.”

### Check repair progress

While the mission is active, the manager revisits unassigned and open P0 findings within an hour and P1 findings within a day. Usage and retry limits still apply. The regular worker keeps its schedule. Check `follow_up` for the stage, next review, and alerts.

```sh
vapor mission repair retry --mission REPAIR_ID --stage reproduced --detail "A lost reply sent two uploads."
```

Choose `investigating`, `reproduced`, `fixing`, `review`, `merged`, or `verifying`. Add `--pr` with the full HTTPS pull request URL. Omitting it keeps the current link. Vapor uses local PR observations and calls the manager when checks fail, the change stalls, or a merge needs verification. If the same finding changes repeatedly, Vapor shows the latest alert and spaces extra reviews at least 15 minutes apart. An earlier priority deadline still applies. Linking a PR starts no watcher. A missing observation prompts investigation. Test the original case on the resulting build before marking the finding verified.

The manager counts P0 and P1 findings across the report. Before accepting completion, Vapor compares both counts with the recorded findings, including verified and deferred entries. If a turn ends before the manager records every finding, Vapor keeps the earlier count across restarts. The manager must record the missing findings or explain a counting error in the log. A correction leaves every recorded finding in place.

After the handoff, the finding moves from unassigned to open. Either mission shows the owner and its current state. Tap the owner in mission details to open its entry in the list. A paused owner waits for you to resume it. The handoff changes neither brief nor permissions. Repeating the same handoff leaves the latest result in place.

An open finding prevents completion. Keep a manager on the mission until it resolves the open work and accounts for the reported totals. Vapor checks both before switching to `--notify-only`. After verifying the repair, record the evidence in the receiving mission.

```sh
vapor mission finding retry --mission REPAIR_ID --state verified --detail "Run 42 sent one upload after a lost reply."
vapor mission show REPORT_ID --json
```

Use `deferred` with a specific reason when the repair falls outside the agreed scope. The original report keeps its date. The findings show later decisions and verification. Vapor tracks entries recorded by the manager, the mission chat, or you. A mention in a log or document alone creates no assignment.

If a repair mission reaches its deadline with an open finding, check its workers and any pending results first. To pass the next step to another mission, name the paused or archived owner from your own terminal. Vapor checks the owner and the finding together. All three missions record the transfer or none do.

```sh
vapor mission take retry --from REPORT_ID --replace-owner REPAIR_ID --mission NEXT_ID
```

## Change the brief or stop work

Open the mission’s chat to change the brief or direct its workers. You can also use `vapor mission edit` from your own terminal. Workers can report results and problems in the log.

To keep a mission active after it meets the brief, ask an agent outside the mission to run this command.

```sh
vapor mission edit "Tutorial" --keep-going --json
```

In **Needs you**, review the stop conditions and any other changes in the request. **Allow once** applies them together. **Reject** leaves the mission as it was. Running the command in your own terminal applies it directly.

`--keep-going` removes auto-stop, including `--until` and `--max-checks`. A separate `--for` deadline and any fuel limit stay in effect. A paused mission waits for you to resume it.

To inspect the mission before continuing, pause it and read its status.

```sh
vapor mission pause "Tutorial"
vapor mission show "Tutorial"
vapor mission resume "Tutorial"
```

Pausing stops new starts. Check the log for work already in progress. Archive a mission with `vapor mission archive "Tutorial"` and bring it back with `vapor mission reopen "Tutorial"`.

The heading of the list counts the archived missions. Select that number to see them. After you archive the last mission, the heading stays on the screen for seven days. Select the archived mission and choose **Open chat** to read its chat while the mission stays paused. Choose **Resume** to start work again.

## Require a passing test before a mission finishes

If the tests pass and the mission stays open, look for unfinished requests. From your terminal, replace `ID` with the mission ID from `vapor mission list`.

```sh
vapor work --mission ID
```

A mission can’t finish while it has an open request. Inspect each blocker with `vapor work show` followed by the request number. [Resolve or transfer the request](work.md) before moving the mission to another folder. A check required for one request travels with it. A requirement set on the mission stays with the mission.

A worker says the fix is ready, but the branch changed after the tests ran. Add `--require-checks` to keep the mission open until [Vapor Field](field.md) has a passing result for the current commit. Add `--until-done` to stop scheduled checks when the manager finds the brief met and workers finish. Read the result in **Missions**.

Use matching [source builds](../README.md#build-from-source) of `vapor` and `vapord`. Run these commands from your own terminal outside a session. The example uses a clean checkout of [Vapor’s project checks](../.vapor/checks.json).

```sh
vapor field checks mission.worker.wait
```

This check covers a worker that restarts while the manager is ready to stop, and an idle worker with no result due. Review the definition, the tests, and the command before running them. Creating the mission starts work on your logins. It saves the definition and test contents by digest and leaves the replay to you.

```sh
vapor mission create "Verify that a restarting worker keeps its mission open." \
  --require-checks mission.worker.wait --until-done --json
```

Read `checks.required` for the IDs and digests. A message in `checks.problem` explains what blocks completion. Run the replay from the same checkout.

```sh
vapor field replay mission.worker.wait -- cargo test --locked -p vapor-core --lib \
  missions::stop::tests::auto_stop_waits_for_ -- --format pretty
```

Use the returned mission ID in place of `ID` below, or press → on the mission in Vapor. When every check passes, `checks.problem` is `null`. The manager must also find the brief met. An interrupted replay, a failure, a newer commit, a change to the Field decision on that topic, or a dirty worktree blocks completion. A replay inside a session can help diagnose a failure. Only a replay from your own terminal counts.

```sh
vapor mission show ID --json
```

To change the requirements, review the definitions again and run `vapor mission edit ID --require-checks mission.worker.wait`. Use this after changing the tests, too. You can name 1 to 16 checks separated by commas. Only you can replace the list or remove it with `vapor mission edit ID --clear-checks`. If you move the mission with `--folder`, include one of those options in the same edit. A paused mission waits for you to resume it.

## What happens without you

The manager runs in `vapord`. Outside scheduled judgments, it uses Opus on Claude Code or Astra on Codex at your chosen effort. Each turn takes a login with room, so a mission goes on with Codex when all your logins for Claude Code are full, and with Claude Code when those for Codex are. It runs on a login that is billed per token only if you have no other login for these two. After two unsuccessful repairs, it tries the next repair at `max` on the same model. Each turn lasts at most ten minutes.

The manager wakes for problems, answers, due checks, and results from workers it assigned. With `--until-done`, it also reviews scheduled results and stops the mission once the brief is met and workers finish. Without that option, routine scheduled results wait in the log. When the manager finds the brief met, it checks again after one day. Repeated successes extend the interval to two, four, then seven days.

Vapor looks for your chosen model or a stronger one for each new worker. Workers inherit the effort you chose in the mission chat, then your saved effort for the model or [Default effort](settings.md#choose-how-much-effort-to-use). The manager can raise that level. On another client, it picks that client's first model at medium effort or higher. Workers use Ultra only if you turn it on in the mission chat. You can limit workers to specific models with `vapor mission edit "Tutorial" --models opus,astra`. When its login is full, a worker moves to another client only if you allow the model that it would use there. OpenCode requires an OpenCode model on the mission's list, even if you saved one as your default.

In a mission's chat and its workers, Claude Code doesn't suggest your next prompt, because each suggestion costs a request to the model. In other sessions, your Claude Code setting decides.

If no login has room at that strength, the worker waits. It gets a weaker model only if you put that model on the mission's list, and a lower effort only if no login offers yours. The mission list shows why while the worker runs, and you get one message in the mission chat. It uses a login that is billed per token only if none of your other logins could run the mission.

The model reads the log, each worker's last answer, and the changes each worker committed inside the mission's folder. For changes elsewhere in the repository, Git shows only file names and counts of lines added and removed.

The model can run on another login than the worker it reads about, so Vapor puts `[redacted]` in place of passwords, keys, and tokens in these texts. A session that runs `vapor mission show` gets the log the same way. In your own terminal, the command prints each entry as it was written, but an answer that Vapor shortened for the log has the marks there too. What you or the chat write stays whole, because the manager passes it on to workers. A worker gets your answer to its question as you gave it. The manager and other sessions read that answer with the marks.

Claude Code can also open files in the mission's folder and its copies in the workers' worktrees, and reads them as they are. Codex gets the information in its prompt. The manager can't run commands, change files, or open web pages, even if a file or a worker asks it to.

After six turns in an hour, the manager waits before starting another automatic turn. The mission shows the hourly limit. You can still answer a question or send a note with `vapor mission log "Check the links first." --to "Tutorial"`. Vapor waits 30 seconds for you to finish writing, then starts one turn for your new messages if a login has room. That turn also counts toward the hourly limit.

When you allow or deny a permission request, Vapor logs your choice. The choice starts no turn of its own. If the manager was already working on an answer, Vapor discards that answer and tries again with your decision in the log.

- Vapor retries a worker once if it fails to start, fails to resume, or crashes mid-turn. A reopened worker keeps its conversation. After two failures without a completed turn, the manager receives the error and retry time. It can change the assignment or work on another part of the brief. The wait before another attempt starts at 30 seconds and doubles with each failure, up to six hours.
- If the mission chat fails, Vapor tries to reopen it. If that fails, Vapor waits 30 seconds and starts a new chat. Further failures go to the manager. Vapor retries the chat while the mission continues.
- In a Git repository, each worker gets a branch of its own and a worktree in `~/.local/state/vapor/worktrees`. If Git can't create one, the log shows Git's message, and Vapor tries again every minute. In any other folder, one worker works at a time.
- After a merge, Vapor removes the worktree if it's clean. It can clear ignored caches such as `node_modules` and a `target` folder with a valid `CACHEDIR.TAG`. Other ignored files, such as `build/results.pdf`, keep the worktree and branch. The mission log tells you where to find them. If the worker gets more work after cleanup, Vapor creates a new worktree before reopening the session.
- When no login has room, nothing starts. The mission shows when the first one resets and goes on then.
- After three failed manager turns in a row, you can choose **Try again now** or **Pause the mission** in **Needs you**. If you leave the question open, the workers carry on, and the manager tries again after an hour.
- After a restart of Vapor, Rex, or the computer, the mission goes on from its log. Sessions that went away with Rex open again.
- If Vapor can't read a mission's saved records, the list shows why. Open workers keep their folders. Vapor checks again on each pass and alerts you in **Needs you** after ten minutes. When it can read the records again, the alert clears and the mission follows its previous schedule. A mission you paused stays paused.
- If Vapor can't import saved missions, managers and new workers wait. Open sessions stay open. Vapor retries after a minute. After two failures, **Needs you** shows one notice until the import succeeds or you dismiss it.

If you close the chat, Vapor archives the mission a minute later. If you close the whole Missions group in Rex, its missions pause, and **Needs you** asks whether to resume them.

You can leave failed workers to the manager. About every 30 seconds, Vapor checks for panes it opened in Rex. It closes a failed worker's pane when the pane is still in its original group and Rex confirms the program has ended.

An archived mission closes its tabs. After a restart of Rex, the manager reopens the sessions it needs and closes the tabs of finished workers. A tab stays open if you've used the shell in it.

## See what a mission used

Press Enter on a mission to see how much fuel it used in the last seven days and in all. Each bar shows one day, with today on the right. Lines mark switches and requests that needed you. Open a worker’s session to see its use over shorter intervals.

One fuel is one US cent at the price of the API. Vapor counts the mission’s chat, its manager, all its workers, and the agents that they start, on every login. Vapor reads usage from the files each client keeps on this computer. The numbers can be half a minute behind. For Grok Build, Vapor reads the token counts in the session’s `usage.json`. With [Trail 0.6.27](https://github.com/vaportown/vapor-trail/releases/tag/v0.6.27), Vapor prices Grok 4.7 at [xAI’s text token rates](https://docs.grok.com/developers/pricing) from [models.dev](https://models.dev/). Grok 5 Beta needs a catalog update that includes its rates. A total says “at least” when a rate is missing or a group of calls crosses a price threshold and Grok reports only their combined counts.

The details say “at least” when Vapor can’t read or price a part of the work, or hasn’t been able to count for two minutes. Codex’s automatic review has no price, fast mode costs more than Vapor counts, and Vapor reads no numbers from OpenCode. For a mission that began before Vapor counted, the total stays “at least,” and the seven days are complete after a week.

A mission has no limit until you set one. Tell its chat “at most 500 fuel a week,” or set it from your own terminal:

```sh
vapor mission edit "Tutorial" --limit 500
```

With a limit alone, Vapor counts the last seven days. At the limit, no worker starts or gets more work, and workers finish the turn they are in. News about their pull requests waits until the mission goes on, and so it does while a mission is paused. The manager still tells you what is left to do, and **Needs you** asks once whether to raise the limit, wait, or pause. The mission goes on by itself on the first day that leaves room, and the list names that day. The chat can lower a limit. When it wants a higher one, Vapor asks you. Work without a price doesn’t count toward the limit. `--limit off` takes the limit away.

After a start, Vapor first counts what a mission with a limit used, and starts nothing new there until it has. If it can’t count for about two minutes, the list says so, and **Needs you** asks once whether to go on without the count, wait, or pause. The limit applies again as soon as Vapor can count.

### Set a target for flexible work

```sh
vapor mission create "Improve the test corpus. Keep small cases that find a new failure. Report each finding." --target 500 --limit 650 --flex 6h
```

Vapor starts with an allowance of 500 fuel. It compares the last seven days with seven times today’s use and adds an estimate for work in flight. The higher forecast can delay a start. The deadline for that delay stays fixed across restarts.

With complete prices and a fresh worker result, a manager assigning more work near the target can add up to a tenth of the original target at a time. In this example each increase adds at most 50 fuel. Each further increase needs new evidence and use of the previous allowance. The increases expire seven days after the first one. Without a higher limit, the allowance stays at the target. The manager cannot raise the 650 limit.

A paced mission waits for capacity without asking you to buy more. Missing counts can delay starts. A lower bound on usage cannot authorize an increase. These settings control new assignments. A running turn can take use above the allowance.

## Report from a worker

Inside the mission, leave its ID out. Record the result and use a separate question for any decision you need.

```sh
vapor mission log --result "The first example passes on Linux."
vapor ask --no-wait "Should the tutorial also cover macOS?"
```

The answer goes into the mission log. Keep private material out of the log. Run `vapor mission --help` for the worker and schedule options.
