# Follow an upstream fix and reach the session that needs it

Your application carries a workaround for a parser bug. You have sent a patch to the parser project. When it merges, someone needs to test the fix against your application, possibly days after the session that wrote it ends.

Set `UPSTREAM_URL` to the full HTTPS URL of the GitHub pull request. Replace `team/app` and the goal with your repository and the step you want to remember. Run this in the Vapor session that should receive updates.

```sh
vapor prs track "$UPSTREAM_URL" --external \
  --followup-repo team/app \
  --followup-goal "Test the merged parser against the empty-input case before removing the workaround."
vapor prs list
```

Vapor stores the URL, the session, and the follow-up on this host. When it sees the merge, it queues a reminder for the session or keeps the work for another session to pick up. You decide when to update the dependency. The upstream project might need to cut a release first.

## Pull request shepherding (`vapor prs`)

Use [`vapor land --no-merge`](landing.md) for the checks on a change you pushed. Use `vapor prs track` when the next step depends on a review, a merge upstream, or work that could outlast a landing. Tracking a change gives Vapor no instruction to merge it.

### Commands

| Goal | Command |
| --- | --- |
| Register a change on this host | `vapor prs track <url>` |
| See the tracked IDs and state | `vapor prs list --json` |
| Refresh the tracked changes | `vapor prs sweep` |
| Stop tracking the change | `vapor prs untrack <id>` |

Use `--external` for work in another project. Inside Vapor, `track` picks up the calling session. Pass `--session <id>` to name the recipient explicitly. Supply `--followup-repo` and `--followup-goal` together. Use `--followup-ref` to attach a reference such as the commit that introduced the workaround.

<a id="background-supervisor-and-ground-truth-revival"></a>
### How Vapor handles an update

`vapor prs list` shows up to 200 tracked PRs, open ones first. By default, `vapord` checks up to 200 active records every 15 minutes. It rotates through the full list even when a read fails. Closed PRs and merges with no pending follow-up take no slots. On an open change the [decision order](../crates/vapor-core/src/shepherd.rs) is a merge conflict, a failed check, a check that asks for action, a workflow that GitHub holds, new feedback from a reviewer, then inactivity.

To [find untracked work](missions.md#find-a-pr-you-opened-outside-vapor), run `vapor shepherd sweep --github --json`. This reads your open GitHub.com PRs without enrolling them in the watcher. The health check groups local reminders by PR and skips old commits and finished work. Follow-ups after a merge stay separate. Use `vapor prs revivals` for the delivery queue.

- **Session running.** Conflicts, failed checks, requests for action, and post-merge reminders wait for a main prompt. A review or inactivity reminder can arrive via `/btw` in Codex or Antigravity. In Claude Code it waits for a main prompt too. A review alert points to the discussion. Read the comment on GitHub and treat it as external input.
- **Session ended.** Check the recorded commit against the latest one on GitHub before you resume work. See `vapor prs --help` for how to list and acknowledge pending reminders.
- **Upstream change merged.** Vapor triggers the registered follow-up once. For the parser example, check which version contains the fix, rerun the empty-input case, then decide whether to remove the workaround.

An open change with an update timestamp becomes eligible for an inactivity reminder after 48 hours by default. `vapor prs sweep --stale-hours 72` uses three days for that sweep.

Set `VAPOR_PR_SHEPHERD_INTERVAL_SECS` in the daemon's environment to change the background interval. Zero turns off background sweeps. Positive intervals have a 60-second minimum. The comma-separated `VAPOR_PR_SHEPHERD_OWNERS` and `VAPOR_PR_SHEPHERD_AUTHORS` settings enable background discovery on GitHub.

<a id="courteous-session-messaging-vapor-msg"></a>
## Ask another session with `vapor msg`

While the patch is in review, you might want to ask the session running the application tests which case fails. To reach another session on the same host, set `SESSION_ID` to its ID.

```sh
vapor msg send "$SESSION_ID" "Which empty input failed?" --expect-reply
```

### Bidirectional ask and reply

Vapor identifies the sender by the session key. If you use `--from`, name your own session. Outside a session, you send as the person and have no session to receive replies.

The command reports a message ID. A queued message can be waiting for the recipient's prompt. With `--expect-reply`, Vapor puts a reply command with a separate correlation ID ahead of the question.

Only the receiving session can reply. Use the ID from that message. Vapor routes the answer back to the session that asked.

```sh
vapor msg reply "$CORRELATION_ID" "The empty string failed. A single newline passed."
```

Put flags before `--` when the message begins with a dash, as in `vapor msg send "$SESSION_ID" -- "-v reproduces it"`.

### Stop a question when its answer no longer matters

Suppose you only need to know whether to hold a release for the parser fix. Check `vapor land --list` first. If the release is still open, set `RELEASE_URL` to the full URL of the release pull request.

```sh
vapor msg send "$SESSION_ID" "Should we hold the release for the parser fix?" \
  --until-merged "$RELEASE_URL" --expect-reply
```

The question and any queued replies stop when `vapor land` on this host records that merge. The watch can start after you send the message. Sending alone starts no watch. Passing checks, a stopped watch, and a different pull request leave the question open. Leave the flag off if the recipient should still test the parser after the merge.

For a request you can read in `vapor work`, use `--until-done "$WORK_ID"` instead. Finishing or cancelling the request stops its queued messages. Vapor cannot recall a message a wrapper already took to type.

Set `MESSAGE_ID` to the ID from `send` or `reply`. Check it before sending a reminder.

```sh
vapor msg status "$MESSAGE_ID"
```

Only the sender can check that ID. Delivery and resolution appear separately. For example, the recipient can receive the question before the merge, while the reply is still queued. After the merge, the question shows `delivered`, the resolution shows `merged`, and the reply shows `resolved`. Vapor keeps these receipts with inbox messages for about seven days.

Send a question with `--mode main --expect-reply` to get one notice if the recipient hasn't claimed it after 30 minutes. Questions queued before this feature wait without a notice. A pending notice keeps the sender open when you use “Close finished sessions”. The notice waits for a free prompt and gives ordinary messages priority. If delivery of that notice is interrupted, Vapor skips the retry. The original question stays queued, so check its status before sending anything else.

Up to six consecutive main messages from sessions can share a prompt. After 30 minutes, up to 32 consecutive messages that have waited that long can share one notice. Messages from a person stay separate. Vapor keeps each sender and reply command. The notice gives the recipient a `vapor msg read` command. Shorter waits use the same command when the full text won't fit. Until the recipient opens it, the sender sees `notified`. Reading again shows the messages that still matter.

Resetting either conversation closes the reply address. If the sender resets first, the recipient can still read a pending request without the reply command. Resetting the recipient's conversation closes access to earlier batches.

### Delivery modes

| Mode | When to use it | When the message can arrive |
| --- | --- | --- |
| `btw` (default without a condition) | A question the other session can answer during a turn | During a turn, via `/btw` in Codex and Antigravity and as an ordinary message in Claude Code. |
| `main` (default with either condition on `send`) | A new instruction that should wait its turn | After the foreground turn finishes, even if background work continues. |
| `urgent` | A blocker that requires attention during a turn | During foreground work when the person is free. |

For `btw` and `urgent`, the host wakes the recipient when it queues a message. The wrapper can type into the first free editor it recognizes during a turn. It checks the full draft before pressing Enter. Both modes expire two minutes after the host queues the message, even if a side question falls back to a main prompt. The inbox records the outcome as `expired`. Use `--mode main` for work that can wait longer.

Claude Code holds a message that arrives during a turn. Its model reads the message with the next tool result, or as the next prompt if the turn ends first. Claude Code can move a running command to the background so that the model reads the message sooner. The command keeps running. Vapor leaves Claude Code's own `/btw` to you. That command answers in a panel that keeps the keyboard until you close it, and the conversation sees neither the question nor the answer.

Codex answers `/btw` in a side chat, which takes the keyboard. As soon as the question is in, Vapor presses `Ctrl+/`, the key that switches between the side chat and the main conversation. Your next words and the next message then go to the main conversation while Codex answers on the side. If you type before the side chat opens, the keyboard stays there. It also stays there if a Codex `config.toml` or a `-c` option sets `tui.keymap`, because the key can have another meaning then. Messages wait until you go back to the main conversation.

If the host omits the deadline, the wrapper can limit only the time it holds a `btw` or `urgent` message. The wrapper applies [updates](../README.md#update) at an idle prompt.

### Delivery readiness states

The [delivery rules](../crates/vapor-core/src/messaging.rs) use the state the wrapper reports to `GET /v1/sessions/{id}/inbox`. Every mode waits while the person types, has a draft in the composer, or has an approval open. A prompt that Claude Code suggests in an empty composer isn’t a draft, and the message takes its place. While the transcript of one of its agents is open, Claude Code sends what you type to that agent. Messages for the session wait until you go back to the main conversation.

| Reported state | Delivery |
| --- | --- |
| `idle_prompt` | All modes can arrive at an empty prompt. |
| `turn_done_background_running` | All modes can arrive if the wrapper reports that the foreground prompt is free. |
| `actively_working` | Urgent messages can arrive, and side questions in Codex, Antigravity, and Claude Code. |
| `human_active` | Every message waits. |

When Vapor detects `/new` in Codex or Antigravity, or `/clear` in Claude Code, the host retires queued messages and mutes earlier pull request notices for that conversation. The watches continue. If the host lacks inbox reset support, the wrapper pauses session messages and pull request notices, including new ones. Check `vapor land --list` and GitHub. Delivery can resume after a conversation reset succeeds on an updated host.
