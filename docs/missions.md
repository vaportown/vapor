# Follow a mission

You or an agent in a regular Vapor session can start a mission from the project folder. The mission can keep using your logins after the session ends. This command requires a build of both `vapor` and `vapord` that supports `mission create`. In 0.8.4 and earlier, start from the Vapor screen.

```sh
vapor mission list
vapor mission create "Check the tutorial examples and report failures." --json
```

Use the returned `id` with `vapor mission show` to check progress. If the reply is lost, repeat the command from the same session. Vapor returns the same mission for the same brief, folder, and key. To start a separate copy, add `--key second`. Use `--folder PATH` to choose another folder or `-` to read a brief from standard input.

You can [track a review in a single session](work.md) with Vapor 0.8.14. Start a mission when you need a manager to choose the next step after you leave. Creating the mission leaves the request with its session until you [transfer it](work.md#change-who-follows-up).

The log records which session started the mission. You and its own chat can change it. The session that started it cannot change its settings, and mission workers and chats cannot start another mission. The chat and manager read the full brief, so keep credentials out of it. Vapor rejects an agent's brief if it detects a possible secret.

Ask your agent to “Start a mission in this project to check the tutorial examples and report failures. Give me the mission ID.”

To start one on screen, run `vapor` in a Rex pane. At the prompt, press Tab and choose **Mission**. Check the folder, write the brief, and press Enter.

```sh
vapor mission list
vapor mission show "Tutorial" --log 5
```

Replace `Tutorial` with the title or ID from the list. Add `--json` to either command to inspect the result from a script. Use `vapor mission list --all` to include archived missions.

## Find unfinished work with Vapor Shepherd

Suppose you close a Rex pane after an agent edits a file. To find the checkout, run a sweep from the project folder. [Vapor 0.8.13](https://github.com/vaportown/vapor/releases/tag/v0.8.13) includes the sweep and setup switch. Use it with projects you trust. In that release, Git can run configured helpers during a sweep.

```sh
vapor shepherd sweep --dir .
```

Look for `closed_in_rex_with_work`. The report names the session, folder, and signs of unfinished work. If another live session shares that checkout, Shepherd leaves those changes out of the closed session’s report. To inspect a known checkout directly, run `git status --short` there.

A [source build](../README.md#build-from-source) of both the CLI and the service disables Git file monitors and clean filters during inspection. It reports when it reaches the worktree limit.

A sweep uses local records and Git. It starts no agent, reopens no pane, and changes no branch. Run `vapor shepherd sweep --json` for the whole computer. Check `unknowns` and `summary.truncated` before relying on an empty list. For example, while Rex is disconnected, Shepherd can’t tell which panes are missing. Check changes inside Git submodules separately.

By default, Shepherd looks back seven days for ended sessions and uses 30 minutes for a stalled wait. Use `--since all` to include older records, `--stale 1h` to allow a longer wait, or `--no-missions` to skip mission work. The report also covers tracked pull requests and [landings](landing.md). Check the current branch and review before acting.

### Choose scheduled health checks

Setup selects **Run Vapor Shepherd**. Turn it off before choosing **Keep these** if you only want manual sweeps. In 0.8.13, `vapor settings shepherd off` pauses a saved mission. If you have no mission yet, the command doesn’t save your choice.

The default mission queues a low-effort worker when you confirm and every two hours after that. It checks Vapor, login health, disk space, and unfinished work, then writes to the mission log. The worker and manager use your login allowance.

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

The Vapor screen lists your missions. First comes what needs you, then what works, then the rest in the order of their next check, and paused missions at the end.

```text
❖ MISSIONS · 3 active                        8 archived
  ● Tutorial                                    working
    gde ━━━━━━━━ 118f · The first example runs again.
  ○ New issues each day                          Thu 9a
    api ━━━─────  46f · Six answered today, none left.
  ○ Package updates                              Mon 9a
    api ━━━━━━──  92f · Eleven updates merged.
```

Beside the title stands what the mission does, or when Vapor checks it next. The row below ends with what the manager said last. In a low pane, each mission takes one row, without the manager’s words.

The three letters name the repository. The bar compares [what your active missions used](#see-what-a-mission-used) in the last seven days, and the one that used the most fills it. `118f` stands for 118 fuel. A single active mission has nothing to compare with, so its row shows the number alone. From 80% of [its limit](#see-what-a-mission-used) on, the row says how much of the limit the mission has used.

Press ↓ until a row has the highlight. The line at the bottom shows the mission’s folder, its schedule, its models, and its fuel, as far as they fit. Press Enter to open the chat. Press → to see the brief, the workers, and the newest lines of the log, with **Pause**, **Check now**, and **Archive** below them. Press ← to go back to the row.

## Change the brief or stop work

Open the mission’s chat to change the brief or direct its workers. You can also use `vapor mission edit` from your own terminal. Workers can report results and problems, but only you and the chat can edit the brief.

```sh
vapor mission pause "Tutorial"
vapor mission show "Tutorial"
vapor mission resume "Tutorial"
```

Pausing stops new starts. Check the log for work already in progress. Archive a mission with `vapor mission archive "Tutorial"` and bring it back with `vapor mission reopen "Tutorial"`.

The heading of the list counts the archived missions. Select that number to see them. After you archive the last mission, the heading stays on the screen for seven days. Press Enter on an archived mission to read its chat while the mission stays paused, or press → and choose **Resume** to start work again.

## Require a passing test before a mission finishes

If the tests pass and the mission stays open, look for unfinished requests. From your terminal, replace `ID` with the mission ID from `vapor mission list`.

```sh
vapor work --mission ID
```

A mission can’t finish while it has an open request. Inspect each blocker with `vapor work show` followed by the request number. [Resolve or transfer the request](work.md) before moving the mission to another folder. A check required for one request travels with it. A requirement set on the mission stays with the mission.

A worker says the fix is ready, but the branch changed after the tests ran. Add `--require-checks` to keep the mission open until [Vapor Field](field.md) has a passing result for the current commit. Add `--until-done` if you also want Vapor to stop the mission and notify you when the manager finds the brief met and workers finish.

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

The manager runs in `vapord`. It uses Opus on Claude Code or Astra on Codex at your chosen effort. Each turn takes a login with room, so a mission goes on with Codex when all your logins for Claude Code are full, and with Claude Code when those for Codex are. It runs on a login that is billed per token only if you have no other login for these two. After two unsuccessful repairs, it tries the next repair at `max` on the same model. It wakes when a worker finishes, something goes wrong, you answer, or a check is due. Each turn lasts at most ten minutes. When the manager finds the brief met, it checks again after one day. Repeated successes extend the interval to two, four, then seven days.

Vapor looks for your chosen model or a stronger one for each new worker. Workers inherit the effort you chose in the mission chat, then your saved default or Model quality. The manager can raise that level. On another client, it picks that client's first model at medium effort or higher. Workers use Ultra only if you turn it on in the mission chat. You can limit workers to specific models with `vapor mission edit "Tutorial" --models opus,astra`. When its login is full, a worker moves to another client only if you allow the model that it would use there. OpenCode requires an OpenCode model on the mission's list, even if you saved one as your default.

In a mission's chat and its workers, Claude Code doesn't suggest your next prompt, because each suggestion costs a request to the model. In other sessions, your Claude Code setting decides.

If no login has room at that strength, the worker waits. It gets a weaker model only if you put that model on the mission's list, and a lower effort only if no login offers yours. The mission list shows why while the worker runs, and you get one message in the mission chat. It uses a login that is billed per token only if none of your other logins could run the mission.

The model reads the log, each worker's last answer, and the changes each worker committed inside the mission's folder. For changes elsewhere in the repository, Git shows only file names and counts of lines added and removed.

The model can run on another login than the worker it reads about, so Vapor puts `[redacted]` in place of passwords, keys, and tokens in these texts. A session that runs `vapor mission show` gets the log the same way. In your own terminal, the command prints each entry as it was written, but an answer that Vapor shortened for the log has the marks there too. What you or the chat write stays whole, because the manager passes it on to workers. A worker gets your answer to its question as you gave it. The manager and other sessions read that answer with the marks.

Claude Code can also open files in the mission's folder and its copies in the workers' worktrees, and reads them as they are. Codex gets the information in its prompt. The manager can't run commands, change files, or open web pages, even if a file or a worker asks it to.

After six turns in an hour, the manager waits before starting another automatic turn. The mission shows the hourly limit. You can still answer a question or send a note with `vapor mission log "Check the links first." --to "Tutorial"`. Vapor waits 30 seconds for you to finish writing, then starts one turn for your new messages if a login has room. That turn also counts toward the hourly limit.

When you allow or deny a permission request, Vapor logs your choice. The choice starts no turn of its own. If the manager was already working on an answer, Vapor discards that answer and tries again with your decision in the log.

- Vapor retries a worker once if it fails to start, fails to resume, or crashes mid-turn. A reopened worker keeps its conversation. After two failures without a completed turn, **Needs you** shows the error and asks what to try next. The wait before another attempt starts at 30 seconds and doubles with each failure, up to six hours.
- If the mission chat fails, Vapor tries to reopen it. If that fails, Vapor waits 30 seconds and starts a new chat. After a third failure, **Needs you** asks what to try next. The mission continues without the chat.
- In a Git repository, each worker gets a branch of its own and a worktree in `~/.local/state/vapor/worktrees`. If Git can't create one, the log shows Git's message, and Vapor tries again every minute. In any other folder, one worker works at a time.
- After a merge, Vapor removes the worktree if it's clean. It can clear ignored caches such as `node_modules` and a `target` folder with a valid `CACHEDIR.TAG`. Other ignored files, such as `build/results.pdf`, keep the worktree and branch. The mission log tells you where to find them. If the worker gets more work after cleanup, Vapor creates a new worktree before reopening the session.
- When no login has room, nothing starts. The mission shows when the first one resets and goes on then.
- After three failed manager turns in a row, you can choose **Try again now** or **Pause the mission** in **Needs you**. If you leave the question open, the workers carry on, and the manager tries again after an hour.
- After a restart of Vapor, Rex, or the computer, the mission goes on from its log. Sessions that went away with Rex open again.
- If Vapor can't read a mission's saved records, the list shows why. Open workers keep their folders. Vapor checks again on each pass and alerts you in **Needs you** after ten minutes. When it can read the records again, the alert clears and the mission follows its previous schedule. A mission you paused stays paused.
- If Vapor can't read missions from a previous version, managers and new workers wait. Open sessions stay open. Vapor retries after a minute. After two failures, **Needs you** shows one notice until the import succeeds or you dismiss it.

If you close the chat, Vapor archives the mission a minute later. If you close the whole Missions group in Rex, its missions pause, and **Needs you** asks whether to resume them.

An archived mission closes its tabs. After a restart of Rex, the tab of a finished worker closes too. A tab stays open if you've used the shell in it.

## See what a mission used

Press → on a mission to see how much fuel it used in the last seven days and in all. One fuel is one US cent at the price of the API. Vapor counts the mission’s chat, its manager, all its workers, and the agents that they start, on every login. The numbers come from the files that Claude Code, Codex, and Antigravity keep on this computer, and they can be half a minute behind.

The details say “at least” when Vapor can’t read or price a part of the work, or hasn’t been able to count for two minutes. Codex’s automatic review has no price, fast mode costs more than Vapor counts, and Vapor reads no numbers from OpenCode. For a mission that began before Vapor counted, the total stays “at least,” and the seven days are complete after a week.

A mission has no limit until you set one. Tell its chat “at most 500 fuel a week,” or set it from your own terminal:

```sh
vapor mission edit "Tutorial" --limit 500
```

The limit is for the last seven days. At the limit, no worker starts or gets more work, and workers finish the turn they are in. News about their pull requests waits until the mission goes on, and so it does while a mission is paused. The manager still tells you what is left to do, and **Needs you** asks once whether to raise the limit, wait, or pause. The mission goes on by itself on the first day that leaves room, and the list names that day. The chat can lower a limit. When it wants a higher one, Vapor asks you. Work without a price doesn’t count toward the limit. `--limit off` takes the limit away.

After a start, Vapor first counts what a mission with a limit used, and starts nothing new there until it has. If it can’t count for about two minutes, the list says so, and **Needs you** asks once whether to go on without the count, wait, or pause. The limit applies again as soon as Vapor can count.

## Report from a worker

Inside the mission, leave its ID out. Record the result and use a separate question for any decision you need.

```sh
vapor mission log --result "The first example passes on Linux."
vapor ask --no-wait "Should the tutorial also cover macOS?"
```

The answer goes into the mission log. Keep private material out of the log. Run `vapor mission --help` for the worker and schedule options.
