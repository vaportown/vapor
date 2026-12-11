# Courteous session messaging and pull request shepherding

Vapor separates short-lived CI landing (`vapor land`) from long-lived pull request babysitting (`vapor prs`) and non-interrupting cross-session communication (`vapor msg`).

## Courteous session messaging (`vapor msg`)

When one session or the daemon needs to ask another live session a question, interrupting an active turn can sidetrack the recipient's current plan. Vapor models four session delivery states in its protocol and three message delivery modes so messages arrive at the right moment without hijacking focus.

### Delivery readiness states

The wire protocol defines four readiness states on `GET /v1/sessions/{id}/inbox`:

| State | Meaning |
| --- | --- |
| `idle_prompt` | The main turn finished, the prompt is empty, and no background work is running. Emitted by wrapped sessions when idle. |
| `turn_done_background_running` | The main turn finished and the prompt is free, while background subagents or shells are still running. Supported by the daemon policy for callers and harnesses that report it. |
| `actively_working` | The agent is streaming or running foreground tools while the composer is empty and no approval dialog is open. Emitted by wrapped sessions so `/btw` side-chat can still deliver. |
| `human_active` | The person is typing, has a draft in the composer, or has an approval dialog open. Blocks all delivery. |

### Delivery modes

| Mode | Behaviour |
| --- | --- |
| `btw` (`btw_side_chat`) | Default for `vapor msg send` and `vapor msg reply`. Prefixed with `/btw Vapor: ` so harnesses answer in a side chat without derailing the active turn. Delivered during `idle_prompt`, `turn_done_background_running`, or `actively_working` when the composer is free and the person is quiet. Falls back to `main_turn` if a wrapper reports `supports_btw=false`. |
| `main` (`main_turn`) | Delivered as a regular `Vapor: ` prompt only during `idle_prompt` or `turn_done_background_running`. Deferred while the agent is actively working. |
| `urgent` (`urgent_interrupt`) | Delivered even while the agent is actively working (still defers while `human_active`). Reserved for blocked or broken work. |

### Bidirectional ask and reply

```console
$ vapor msg send <session-id> "Did the benchmark pass?" --mode btw --expect-reply
Queued btw_side_chat message msg/m-6759a010-1/1 for <session-id> (correlation_id: m-6759a010-1).
```

When `--expect-reply` is set, the delivered prompt puts the correlation ID and reply command ahead of the body so line truncation never drops the handle:

```console
$ vapor msg reply m-6759a010-1 "Yes, p99 was 120us."
```

`vapord` routes the reply back to the asking session using `session_inbox_meta`. Pass `--` before message text if the text starts with `-`.

## Pull request shepherding (`vapor prs`)

`vapor land` watches a single commit for up to 24 hours and queues squash auto-merge. Longer-lived change requests across GitHub/GHE, GitLab, Bitbucket, Forgejo/Gitea/Codeberg, Azure DevOps, SourceHut (`sr.ht`), Gerrit, Phabricator/Phorge, Tangled, and AWS CodeCommit (including external upstream pull requests filed to fix dependencies or upstream bugs) need durable tracking across days and daemon restarts. See the [forge coverage matrix](forge-coverage.md) or run `vapor prs forges` for exact per-forge capabilities.

### Commands

```console
$ vapor prs list [--json]
$ vapor prs forges [--json]
$ vapor prs track <url | owner/repo#number | group/project!number | ~owner/list#number> \
    [--forge <forge>] [--host <hostname>] \
    [--external] [--session <id>] \
    [--followup-repo <repo>] [--followup-goal <text>] [--followup-ref <ref>] [--json]
$ vapor prs untrack <id | owner/repo#number | group/project!number> [--json]
$ vapor prs sweep [--forge <forge>] [--host <hostname>] \
    [--discover-owner <org>] [--discover-author <user>] [--stale-hours <hours>] [--json]
$ vapor prs revivals [--json]
$ vapor prs ack <event-key> [--json]
```

### Background supervisor and ground-truth revival

`vapord` runs a background pull request shepherd loop every 15 minutes (`VAPOR_PR_SHEPHERD_INTERVAL_SECS` overrides the interval; comma-separated `VAPOR_PR_SHEPHERD_OWNERS` and `VAPOR_PR_SHEPHERD_AUTHORS` enable automatic discovery of open pull requests).

On each sweep, `vapord` inspects active tracked pull requests in bounded parallel batches via `gh pr view` and evaluates state transitions in `vapor_core::shepherd`:

- **Live owning session:** `vapord` queues a `/btw` side-chat alert for new external reviewer activity or staleness, and a `main_turn` prompt for merge conflicts, failing checks, or post-merge follow-ups. Raw GitHub comment text is never interpolated into typed prompts; reviewer alerts point the session to `gh pr view --comments` to read feedback as untrusted data.
- **Ended owning session (durable ground-truth revival):** If the original session is no longer live (or vanished mid-sweep), `vapord` persists a `RevivalPacket` in SQLite (`pr_revivals`) before recording the event as notified, so background sweeps never drop pending revivals or follow-ups. Inspect pending packets with `vapor prs revivals` and acknowledge handled packets with `vapor prs ack <event-key>`.
- **Post-merge follow-up obligations:** When a tracked pull request registers `--followup-repo` and `--followup-goal`, `vapord` triggers that follow-up once when the pull request transitions to `merged` (for example, bumping a dependency or removing a local workaround after an upstream fix lands).
