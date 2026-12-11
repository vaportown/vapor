# Courteous session messaging and pull request shepherding

Vapor separates short-lived CI landing (`vapor land`) from long-lived pull request babysitting (`vapor prs`) and non-interrupting cross-session communication (`vapor msg`).

## Courteous session messaging (`vapor msg`)

When one session or the daemon needs to ask another live session a question, interrupting an active turn can sidetrack the recipient's current plan. Vapor models four session delivery states and three message delivery modes so messages arrive at the right moment without hijacking focus.

### Delivery readiness states

Each wrapped session publishes its current readiness when polling `GET /v1/sessions/{id}/inbox`:

| State | Meaning |
| --- | --- |
| `idle_prompt` | The main turn finished, the prompt is empty, and no background work is running. |
| `turn_done_background_running` | The main turn finished and the prompt is free, while background subagents or shells are still running. |
| `actively_working` | The agent is streaming or running foreground tools. |
| `human_active` | The person is typing, has a draft in the composer, or has an approval dialog open. |

### Delivery modes

| Mode | Behaviour |
| --- | --- |
| `btw` (`btw_side_chat`) | Default for `vapor msg send` and `vapor msg reply`. Prefixed with `/btw Vapor: ` so harnesses answer in a side chat without derailing the active turn. Delivered during `idle_prompt`, `turn_done_background_running`, or `actively_working` when the composer is free and the person is quiet. |
| `main` (`main_turn`) | Delivered as a regular `Vapor: ` prompt only during `idle_prompt` or `turn_done_background_running`. Deferred while the agent is actively working. |
| `urgent` (`urgent_interrupt`) | Delivered even while the agent is actively working (still defers while `human_active`). Reserved for blocked or broken work. |

### Bidirectional ask and reply

```console
$ vapor msg send <session-id> "Did the benchmark pass?" --mode btw --expect-reply
Queued btw_side_chat message msg/1733920000-1 for <session-id> (correlation_id: corr-1733920000-1).
```

When `--expect-reply` is set, the delivered prompt includes the correlation ID and reply command so the recipient can answer without switching focus:

```console
$ vapor msg reply corr-1733920000-1 "Yes, p99 was 120us."
```

`vapord` routes the reply back to the asking session using `session_inbox_meta`.

## Pull request shepherding (`vapor prs`)

`vapor land` watches a single commit for up to 24 hours and queues squash auto-merge. Longer-lived pull requests, including external upstream pull requests filed to fix dependencies or upstream bugs, need durable tracking across days and daemon restarts.

### Commands

```console
$ vapor prs list [--json]
$ vapor prs track <url | owner/repo#number> [--external] [--session <id>] \
    [--followup-repo <owner/repo>] [--followup-goal <text>] [--followup-ref <ref>] [--json]
$ vapor prs untrack <id> [--json]
$ vapor prs sweep [--discover-owner <org>] [--discover-author <user>] [--stale-hours <hours>] [--json]
```

### Background supervisor and ground-truth revival

`vapord` runs a background pull request shepherd loop every 15 minutes (`VAPOR_PR_SHEPHERD_INTERVAL_SECS` overrides the interval; `VAPOR_PR_SHEPHERD_OWNERS` and `VAPOR_PR_SHEPHERD_AUTHORS` configure automatic discovery of open pull requests).

On each sweep, `vapord` inspects every tracked pull request via `gh pr view` and evaluates state transitions in `vapor_core::shepherd`:

- **Live owning session:** If checks fail, merge conflicts appear, a reviewer requests changes or comments, or an external pull request merges, `vapord` queues a courteous `/btw` alert into the owning session (deduplicated per event key).
- **Ended owning session (ground-truth revival):** If the original session is no longer live, `vapord` emits a `RevivalPacket` containing the current pull request URL, head SHA, action, and an evaluation prompt instructing the revived or fresh session to inspect current `main` first to confirm the pull request is still relevant and not superseded before writing code.
- **Post-merge follow-up obligations:** When a tracked pull request registers `--followup-repo` and `--followup-goal`, `vapord` triggers that follow-up once when the pull request transitions to `merged` (for example, bumping a dependency or removing a local workaround after an upstream fix lands).
