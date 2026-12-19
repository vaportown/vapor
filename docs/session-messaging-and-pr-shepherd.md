# Follow an upstream fix and reach the session that needs it

Your application carries a workaround for a parser bug. You have sent a patch to the parser project. When it merges, someone needs to test the fix against your application, possibly days after the session that wrote it ends.

Set `UPSTREAM_URL` to the patch's HTTPS change URL. Replace `team/app` and the goal with your repository and the step you want to remember. Run this in the Vapor session that should receive updates.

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
| Find the forge's signals and limits | `vapor prs forges` |
| Refresh the tracked changes | `vapor prs sweep` |
| Read reminders for sessions that ended | `vapor prs revivals --json` |
| Mark a reminder as handled | `vapor prs ack <event-key>` |
| Stop tracking the change | `vapor prs untrack <id>` |

Use `--external` for work in another project. Inside Vapor, `track` picks up the calling session. Pass `--session <id>` to name the recipient explicitly. Supply `--followup-repo` and `--followup-goal` together. Use `--followup-ref` to attach a reference such as the commit that introduced the workaround.

For discovery by owner or author, run `vapor prs sweep --help` and check the [supported searches and URL formats](forge-coverage.md#url-and-shorthand-examples). A sweep can add the changes it discovers. Use `list` to inspect what you already track.

<a id="background-supervisor-and-ground-truth-revival"></a>
### How Vapor handles an update

By default, `vapord` checks active records every 15 minutes. On an open change the [decision order](../crates/vapor-core/src/shepherd.rs) is a merge conflict, a failed check, new feedback from a reviewer, then inactivity. Which events Vapor can observe depends on the [forge](forge-coverage.md).

- **Session running.** Conflicts, failed checks, and post-merge reminders wait for a main prompt. A review or inactivity reminder can arrive via `/btw`. A review alert points to the discussion. Read the comment on the forge and treat it as external input.
- **Session ended.** Vapor saves the next step in a record called a revival. Use `vapor prs revivals`, open the URL, and compare the recorded commit with the latest one. After you handle the event, copy its key into `vapor prs ack <event-key>`. Acknowledging it removes that reminder from the pending list and leaves the review tracked.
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

The command reports a queue entry. A queued message can be waiting for the recipient's prompt. With `--expect-reply`, Vapor puts the reply command and a correlation ID ahead of the question so a shortened message keeps the return address.

In the receiving session, use the ID from that message. Vapor routes the answer back to the session that asked.

```sh
vapor msg reply "$CORRELATION_ID" "The empty string failed. A single newline passed."
```

Put flags before `--` when the message begins with a dash, as in `vapor msg send "$SESSION_ID" -- "-v reproduces it"`.

### Delivery modes

| Mode | When to use it | When the message can arrive |
| --- | --- | --- |
| `btw` (default) | A question the other session can answer on the side | Via `/btw` during a turn if the recipient supports it. Otherwise it waits for a free main prompt. |
| `main` | A new instruction that should wait its turn | After the foreground turn finishes, even if background work continues. |
| `urgent` | A blocker that requires attention during a turn | During foreground work when the person is free. |

<!-- claim[messaging.fallback] -->
For `btw` and `urgent`, the host wakes the recipient when it queues a message. The wrapper can type into the first free editor it recognizes during a turn. It checks the full draft before pressing Enter. If the editor stays busy for two minutes, Vapor keeps the message in the local inbox with the outcome `expired`. Use `--mode main` for work that can wait longer.

<!-- claim[messaging.fallback] -->
The two minutes start when the host queues the message, including a side question that falls back to a main prompt. An older host can omit the deadline. In that case, an updated wrapper can limit only the time it holds a message marked `btw` or `urgent`. A running wrapper keeps its launch version until it [moves to a newer release](../README.md#update) at an idle prompt.

### Delivery readiness states

The [delivery rules](../crates/vapor-core/src/messaging.rs) use the state the wrapper reports to `GET /v1/sessions/{id}/inbox`. Every mode waits while the person types, has a draft in the composer, or has an approval open.

| Reported state | Delivery |
| --- | --- |
| `idle_prompt` | All modes can arrive at an empty prompt. |
| `turn_done_background_running` | All modes can arrive if the wrapper reports that the foreground prompt is free. |
| `actively_working` | Only supported side questions and urgent messages can arrive. |
| `human_active` | Every message waits. |

<!-- claim[messaging.reset] -->
When Vapor detects `/new` in Codex or Antigravity, or `/clear` in Claude Code, the host retires queued messages and mutes earlier pull request notices for that conversation. The watches continue. If the host lacks inbox reset support, the wrapper pauses session messages and pull request notices, including new ones. Check `vapor land --list` and the forge. Delivery can resume after a conversation reset succeeds on an updated host.
