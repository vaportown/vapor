# Read the local health report

When a session pauses during a switch, check whether a replacement ever took over. On the machine that ran the session, read the report before changing any settings.

```sh
vapor health
vapor health --json
```

The [host sample](host-health.md) describes the machine while you run the command. The `development` report covers observations that Vapor saved while local capture was on. A busy CPU in the sample tells you little about a switch that happened an hour ago.

## Did the session continue?

In the version 1 JSON, read `development.enabled` and `development.current.observations` first. Then look at `development.current.switches`. A build can have hundreds of observations and no switches.

A harness can take over before it does any work. If Vapor leaves the prompt unsent in the editor, it records a failure. If you take over typing, it records a withdrawal. After sending a prompt, [Vapor looks for work](../crates/vapor/src/swap/health.rs) in the next session status. A wait for input or an idle editor ends that check. A response to a later turn cannot confirm the switch.

Suppose three sessions continued, one switch failed, and two attempts exhausted the available choices. You’ll see `25` in `development.current.switches.failure.percent`. That’s one failure in four confirmed outcomes. The two exhausted attempts matter to the people waiting. Read that count alongside the percentage.

| Outcomes | `failure.denominator` | `failure.percent` |
| --- | ---: | ---: |
| Three continued, one failed, two exhausted | 4 | 25 |
| Two continued, one withdrawn | 2 | 0 |
| Two unconfirmed | 0 | `null` |

The [calculation](../crates/vapor-store/src/local_health/report.rs) divides `failed` by `failed + continued`. Vapor counts `exhausted`, `withdrawn`, and `unconfirmed` separately. The same distinction applies to other figures in the report. A fraction with no denominator has a null percentage. An empty distribution has a count of zero and null statistics.

<!-- claim[health.recovery] -->
A replacement can exit before its editor appears. Vapor can check the pool again after three seconds if the original session is still waiting at the same limit. It makes at most one quick retry. Vapor skips this retry if the client showed work, a choice or a draft, or if a redraw could have hidden one. Typing in the original session can cancel the wait. Under `switches`, `startup_retries` counts retries that actually began. `continued_after_startup_retry` counts how many led to confirmed work. A successful retry leaves the first failure in `failed`. A single limit can therefore produce two checks and two switch attempts.

<!-- claim[health.recovery] -->
If the original client exits with an error while its replacement starts, Vapor can finish a switch already in progress. It needs a saved request, a hard limit on screen and a matching error in the same conversation. A clean exit, a signal or new input cancels the switch. Under `switches`, compare `continued_after_original_exit` with `original_exits` to see how many of these transfers started work. A canceled turn or an error from a different Codex turn cannot authorize a continuation.

If a conversation log grows during a switch or while Vapor waits to try another client, Vapor checks that the original bytes are intact before reading it again. If the client edits, truncates or replaces that log, Vapor stops the transfer and asks you to check the original pane. Look for `stopped_on_rewrite`. The check keeps a temporary digest in memory. Health records only the outcome.

## Did the new client pick up the request?

<!-- claim[health.recovery] -->
A replacement can clear its editor without starting your request. Check **Automatic recovery** in `vapor health`, or run the following command with the session ID from `vapor sessions`.

```sh
vapor health --session "$SESSION_ID" --json | jq '.development.current.recovery'
```

<!-- claim[health.recovery] -->
Start with `limit_check`. This counts limits Vapor could act on. `detected_by` shows what started each check. Look for `picker` for a rate limit choice, `screen` for a limit on screen or `transcript` for a limit in the client’s log. In Codex, the weekly meter can sit between a refusal and the editor. A low percentage alone never triggers a switch. A question queued above the idle editor keeps the original session waiting for your answer. A retry keeps the first signal. `retrying` means Vapor checked again while waiting for the client to finish writing. `verified` means Vapor had enough evidence to decide what to do. It can still run out of harnesses. Check `switches` to see whether one took over. A screen Vapor never recognized leaves no observation.

<!-- claim[health.recovery] -->
Look at `resume` for interrupted work and `recap` for a finished answer. Under `saved`, check whether Vapor found the request, the last final answer, both, or neither. A first request might have no answer yet. Terminal lines can still help when both fields are missing.

<!-- claim[health.recovery] -->
At a limit, Vapor can recognize a finished Antigravity answer even when the preview is short, the full log arrives first or the service logs a quota error immediately afterward. If only the full log shows a newer request, Vapor waits for the preview and checks again even if the screen stays still. The next client gets a recap request based on the visible terminal. The private log stays behind. For an automatic review in Antigravity, Vapor looks back up to 2 MiB for the request and checks shortened text against the full log. If the request fell outside that window, the records disagree, or the full log already shows another request, Vapor waits. A newer step in the full log also prevents a retry of an earlier error.

<!-- claim[health.recovery] -->
A handoff stays at `submitted` until Vapor sees work begin or finds the matching answer in the new conversation. If the editor clears and neither signal arrives in time, the attempt counts as `unconfirmed`. Vapor keeps checking without sending more input. An answer to the exact handoff can still change that attempt to `started` and the original switch to `continued`. A new limit or your own input ends the check. Starting with 0.7.63, Vapor looks for a new Codex log during startup even while the spinner is visible. A change in the log can bring the next check forward when the terminal stays still.

<!-- claim[health.recovery] -->
When automatic follow-ups are on, `recap_review` shows what happened to the original answer after the recap. A `done` decision means the reviewer found no work to continue. With `needs_person`, the decision belongs to you. Both leave the editor alone. A `withheld` review can mean the log is missing the start of a turn, a question is still open or a repeated result belongs to an earlier turn. Vapor can still switch and recap the saved answer. When a session starts with a request, the review keeps that goal through title changes and harness switches. Starting a new conversation with `/new` or `/clear` retires the goal and pending decisions. When you steer a Codex turn, the review includes your earlier instructions from that turn in order. This also applies when you answer a form on the next turn. If the goal or any of those instructions cannot fit, Vapor skips the review.

<!-- claim[health.recovery] -->
Check `followup` for ordinary reviews. If a client takes longer than expected to record a follow-up, Vapor releases the editor. A later reply to that exact line can still confirm the attempt. Vapor never sends another Enter for that submission. Starting with 0.7.50, `confirmed_late` counts starts that replaced an unconfirmed attempt. They count once in `started`. Waiting longer adds no retry.

<!-- claim[health.recovery] -->
If you see `answers_too_long`, Vapor skipped a follow-up because the review would omit part of the session goal, your request, the final response or your form answers. They share a limit of 19,000 characters after redaction. Form answers can use up to 6,000 of those characters and take priority over earlier conversation.

<!-- claim[health.recovery] -->
Under `question`, a cleared panel means it left the screen. Vapor cannot tell which answer you gave from that change. Check `transient` for retries after temporary errors.

<!-- claim[health.recovery] -->
If Codex hits another limit while recapping, check `recap_review` after the next switch. Vapor can still review the original answer when the log shows the exact recap request followed only by dated progress messages before the refusal. A missing request time or a tool call during that progress leaves the review on hold.

<!-- claim[health.recovery] -->
Each attempt keeps its latest outcome. Trying another reviewer or checking the same answer again updates the attempt. Compare `retried` with `recovered_after_retry`. Under `problem`, the numerator counts failed, timed out, unavailable and unconfirmed attempts. The denominator adds verified limit checks, confirmed starts and decisions for the group you’re reading. It excludes open attempts, withdrawals, withheld input, oversized answers, new limits, caps and question panels. This differs from the switch failure rate above. A missing group means Vapor has no matching observations for it.

## Capture an example

Capture starts off. In Vapor for Mac, open **Settings** > **General** and select **Turn on measurements**. Expand **Advanced** if the control is hidden. You can also run this command in a terminal outside a Vapor session on the machine that runs the session.

```sh
vapor health development on
```

To measure a terminal menu, start a new session after you turn on measurements. You can leave earlier sessions open. Reproduce the issue and read `vapor health --json` again. [Turning it off clears the history](#control-local-capture).

Start with the report for the whole installation. Then choose a narrower view. Replace each placeholder with the value from your run.

| Question | Command |
| --- | --- |
| What happened to one session? | `vapor health --session ID` |
| What did Vapor measure across a Mission’s sessions? | `vapor health --mission ID` |
| How did this combination perform? | `vapor health --harness ID --model ID --client VERSION` |

<!-- claim[health.dispatch-rate] -->
Filters match exact values. To see the dispatch failure rate, run `vapor health` without filters or filter only by Mission. A launch can fail before Vapor knows the session, harness, model, or client version. Filtering by any of those values keeps matching counts and timings but leaves the rate unavailable for both builds.

## Read the evidence

Each stage answers a different question. A wrapper can attach before the first token arrives, and a person can decline an approval after a successful review.

| Question | What to inspect in `development.current` |
| --- | --- |
| Why did I have to intervene? | `approvals.autonomy` counts automatic approvals out of automatic approvals plus requests that reached a person in Auto. Check `causes` for the reason. `intervention` uses the same denominator. `technical_failure` counts faults in attempted reviews. A handoff can be the correct decision. |
| What did the client display while it worked? | `work` groups observed working intervals into tool activity, thinking, and unknown work. Both shares use all three groups. Idle time and approval waits sit outside those intervals. The markers describe what a client displayed. They cannot measure accelerator utilization or prove that an external tool blocked the model. |
| Did tool calls overlap message output? | Compare `output.codex_turns.count` with `output.tokens_per_second.count`. The first counts completed Codex turns with both timed message output and matched calls. The second counts all turns with measured message output. Vapor omits `codex_turns` when no turn has both measurements. |
| Did the session continue after a switch? | `switches` tracks attempts, selection, preparation, and admission. Its failure rate uses failed and continued switches. Inspect exhaustion, withdrawal, and unconfirmed outcomes separately. For automatic and manual sign-in changes, compare authentication and verification times. The total includes saving or restoring the sign-in and sending any notice. Check whether Vapor found the requested sign-in after the change. |
| How long did delivery take? | `dispatches` separates admission, pane startup, wrapper startup, and observed model output. A wrapper can attach before a model responds. Local CLI submissions can also supply a client timestamp. Use both bounds where the native clock has limited precision. A rejected prompt and an unconfirmed launch stay separate from a confirmed failure. |
| How fast did output arrive? | `output` includes the client's time to first token when available. For supported Codex records, message token counts and their generation intervals give tokens per second. `effective_api_tokens_per_second` uses API elapsed time for measured summary requests. Compare each series to itself. |
| How much fuel went to summaries? | `fuel` compares priced summary calls with measured Mission work. `system_share_of_classified` excludes unclassified receipts. `coverage` describes classifications among captured receipts. Estimates, unmetered routing, and sessions without a measured receipt cannot establish a share of total installation spend. |

<!-- claim[health.screen-labels] -->
Check `development.screen_label_coverage.current.classified_share` in `vapor health --json`. If the client shows a tool for 250 ms and only “Working” for another 750 ms, Vapor classifies 25% of that second. The tool label range is 250 to 1,000 ms and the thinking label range is 0 to 750 ms. Each upper bound includes the same 750 ms. A null percentage means no working interval was observed. Zero percent means every observed interval was unclassified.

For each matched function or custom tool call, Vapor measures the time from the request to the result. Within each turn, overlapping calls count once. The report adds these durations across measured turns, separating milliseconds with only calls pending, only message output, both, and neither. Pending calls can include approval waits. Gaps can include other work. Keep this breakdown separate from `work`, which uses screen labels.

<!-- claim[health.launch-timing] -->
In `vapor health`, **Attached sessions** counts launches with and without first token timing. If **Host receipt to first token** is unavailable, look for the measured stages, such as **Pane startup** and **Host receipt to wrapper**. **Client turn to first token** can include later turns. It cannot tell you how long a launch took. For a timed local submission, compare the bounds from CLI submission and host receipt.

When the service and client run different builds, Health reports their observations separately. It cannot combine timestamps across builds. A failure rate stays unavailable until a matching outcome enters the count.

Vapor reads timing data from a Codex conversation while the client holds its file open. It samples on the background timer and when the client returns to idle. A client that exits before the sample, two writers in the same profile, or a missing timing field can leave a turn out of a distribution. If storage is busy, the session continues and the sample can be lost.

## Find a slow approval

Use `vapor health --session ID --json` to inspect `development.current.approvals`. Start with `reviewing` and `waiting`. They count requests last seen in review and requests last seen waiting for you. The oldest observation in each state gives `oldest_review_age_secs` and `oldest_wait_age_secs`. A busy store or a full queue can drop an update and leave an old observation after a session ends. Vapor cannot count a prompt it never recognized. Approval rows omit the client version, so leave out `--client` when reviewing them.

For a terminal menu, `review_ms` starts when Vapor recognizes a request. It ends when Vapor hands the choice to you or sees the client accept its answer. An immediate handoff can take less than 1 ms. `untimed` counts requests without both observations. Each stage reports its own sample count, median (`p50`), and 95th percentile (`p95`). Some intervals overlap.

<!-- claim[health.approval-evidence] -->
If the client seems to have missed an answer, check `terminal_answers` before repeating the command. `accepted` counts confirmed answers, `left_standing` counts menus that stayed on screen, and `unconfirmed` counts other writes without confirmation. A complete work screen, empty prompt, or different command seen by the deadline can finish its short reread. Vapor sends the answer once, whether the key is Enter or a shortcut such as Ctrl+K.

<!-- watch[health.approval-evidence] -->
```sh
vapor health --session ID --json | jq '.development.current.approvals | {terminal_answers, sources, codex_review_turns, reviewer_starts, technical_handoffs}'
```

<!-- claim[health.approval-evidence] -->
`sources` counts the requests Vapor saw in the terminal or approved through a native hook. Older rows can have an unmeasured source. `codex_review_turns` counts completed turns with at least one response attributed to the Codex reviewer. A turn can have several reviews. Vapor cannot infer their decisions from this signal. A null value means it saw no matching response.

<!-- claim[health.approval-evidence] -->
Use `reviewer_starts` to separate process launch (`spawn_ms`) from the wait between launch and the first output on stdout (`first_output_ms`). Only the first attempt contributes. A process on standby has no launch time for this request. A process can start and produce no output.

<!-- claim[health.approval-evidence] -->
`technical_handoffs.per_thousand` reports technical interruptions per 1,000 eligible Auto requests. It counts requests that reached you because the judge timed out or was unavailable, delivery failed, or the client ignored the answer. The denominator includes those handoffs, explicit requests from the judge for your decision, and automatic approvals. Fixed rules, unreadable requests, and voluntary takeovers stay out. A null rate means no eligible requests.

<!-- claim[health.approval-route] -->
In Auto, when Vapor chooses the permission mode for Claude Code or Antigravity, it checks the local host for native review support before launch. If the local host lacks that support, Vapor reads the terminal menu. If Vapor cannot start a local approval connection, you decide in the terminal. A replacement client uses the current connection. If a native hook hands a request to you, Vapor leaves that menu for you to answer.

<!-- claim[health.native-approval] -->
Claude Code and Antigravity can ask Vapor for a decision through a [native hook](../crates/vapord/src/approvals.rs). When Vapor approves through a hook, `review_ms` runs from the time the host receives the request until it decides. `judge_ms` covers the judge call if Vapor made one. The hook replies directly to the client. An approval can therefore raise `approved` without adding a sample for `request_to_write_ms` or `acceptance_ms`.

<!-- claim[health.native-approval] -->
The service records native approvals in the background. At shutdown it gives pending measurements a shared 750 ms to finish. A crash or a longer delay can leave an approval out of the report.

<!-- claim[health.native-approval] -->
The judges share the time left after lookup and local review. Setting a longer timeout for a judge cannot extend the host's deadline. If the host has no decision after 55 seconds, it leaves the choice to you. Vapor counts the handoff when it sees the terminal menu. That menu can omit the reason for the handoff, so `causes` can have fewer entries than `reached_person`.

| Field | Interval |
| --- | --- |
| `auto_review_ms` | Review time for requests Vapor approved in Auto |
| `queue_ms` | From recognition to the start of harness lookup |
| `lookup_ms` | Time spent looking up harnesses |
| `judge_ms` | From the end of lookup until the judge returns, including fallback attempts |
| `verdict_delivery_ms` | From the judge returning until the wrapper receives the result |
| `verdict_to_write_ms` | From receipt of the result until Vapor finishes sending the answer |
| `request_to_write_ms` | From recognition until Vapor finishes sending the answer, including answers that require no judge |
| `acceptance_ms` | From the completed write until the client shows progress, an empty prompt, or a different request |
| `person_ms` | From handoff until the wrapper observes your answer |
| `withdrawn_ms` | From recognition until withdrawal, including any wait after handoff |

Look at `withdrawn_at` when a request disappears. Each withdrawal counts once, at the last stage Vapor could observe. A short screen clear during a redraw keeps one review and its deadline. A blank screen alone cannot confirm an answer.

| Stage | What Vapor observed |
| --- | --- |
| `before_lookup` | The request ended before Vapor recorded a lookup. Some local checks skip lookup. |
| `in_review` | Lookup started. Vapor recorded no result. |
| `after_verdict` | The judge returned a result. Vapor recorded no answer key. |
| `after_write` | Vapor sent an answer and could not confirm that the client accepted it. Check the terminal before trying again. |
| `after_handoff` | The request reached you before it closed. Check `causes` for the reason Vapor asked you. |
| `unmeasured` | The observation lacks stage information. |

Read `withdrawn_on` to see what closed those same requests. Each withdrawal has one stage and one closing event. A count of one in each group can describe a single request.

```sh
vapor health --json | jq '.development.current.approvals | {withdrawn, withdrawn_at, withdrawn_on}'
```

| Event | What Vapor observed |
| --- | --- |
| `client_moved_on` | The client resumed before Vapor could confirm an answer. |
| `different_request` | A different request took the first one's place. |
| `menu_disappeared` | The menu stayed off screen past the wait for a redraw or confirmation. |
| `other_dialog` | Another dialog, such as a usage limit, replaced the menu. |
| `client_exited` | The client exited without showing that it accepted an answer. |
| `client_switched` | The session switched clients with an open request. |
| `interrupted` | The session ended without a complete final screen. |
| `unmeasured` | Vapor has no closing event it can read for this request. |

For a specific request, run `vapor trail approvals --session ID` on the host. When Trail recorded the request, `rationale` can explain a withdrawal or preserve the earlier handoff reason. Treat that output as private. It can include command text and paths.

`causes` groups the requests that reached you. `answer_expired` counts deadlines reached before Vapor could send the answer. A withdrawal contributes no successful review. A technical failure stays in the count if the request is withdrawn or you answer it. Private Mission mailboxes skip wrapper capture.

When `causes.unreadable` is high, check what the client displayed.

```sh
vapor health --json | jq '.development.current.approvals | {causes, unreadable_by_reason}'
```

A command can wrap where a space would change its meaning. Vapor asks you to decide when there are too many ways to join the lines (`wrap_limit`) or when Codex hides lines (`hidden_lines`). A wider terminal can help with wrapping. If Codex hides lines, review the full command in Codex before you answer.

Each unreadable request that reaches you counts once, even if the client withdraws it later. `other` covers remaining cases, such as a menu that changed during review. `unmeasured` means the record lacks a detail Vapor can read. Health keeps these counts without the command or the reviewer's explanation.

## Compare builds

Vapor groups measurements by the version and build revision of the process that observed the outcome. A daemon finishing an older session can write to its own window after an update. A build compiled without a revision uses `local` for that version.

`previous` selects the preceding retained build with matching observations in the order Vapor first observed each build. The two windows contain the full results for the selected filters. `comparisons` takes equal counts of the latest observations in each shared harness, model, and client group. Dispatch failure uses the full mix because a failed launch can lack those identifiers. That comparison is omitted when a filter would remove these failures.

Run `vapor health` to compare Auto across builds. In `vapor health --json`, look for these metrics in `development.comparisons`.

- `auto_review_intervention` compares the share of Auto decisions that reached you. A request that reached you counts once, even if you answered it or the client withdrew it later. A withdrawal before a decision stays out of the denominator.
- `auto_review_withdrawal` compares the share of closed Auto requests that ended without a confirmed answer. Each build contributes withdrawals and recorded answers. Open reviews, pending handoffs, and failures with no recorded outcome stay out. Use `withdrawal` for the rate across the full window.
- `auto_review_latency` compares the median time for requests Vapor approved without a handoff. Fewer completed reviews can make that median fall. Check `withdrawn` and `untimed` alongside the handoff rate.
- `auto_review_failure` compares the technical failure rate in Auto. A judge asking you to decide can raise the handoff rate without raising the error rate.

<!-- claim[health.recovery] -->
For automatic recovery, compare `limit_check_problem`, `resume_problem`, `recap_problem`, `recap_review_problem`, `followup_problem` and `transient_problem`. A lower rate means fewer observed problems. Look at unconfirmed attempts, the outcomes excluded from each rate and confirmation times alongside the comparison.

With fewer than 20 matched observations per build, Vapor reports too few samples. With more data, it compares approximate intervals for median latency, handoff rate, withdrawal rate, or failure rate. Inspect the sample counts and the individual stages before acting on a regression. Repeated calls on the same machine can share a bottleneck. A signal never changes a route, approval setting, or installed build.

## Control local capture

<!-- claim[health.approval-retention] -->
Within the 8,192 slots, Vapor protects up to 1,024 recent approvals, 512 switches and 512 automatic recovery attempts. Other observations can use any unfilled slots. Once the updated writer opens the database, the limit applies to older wrappers that keep writing during the update too.

<!-- claim[health.recovery] -->
Starting with 0.7.63, a session retries a busy Health database for up to 15 milliseconds at startup. If it still cannot open the database, the session runs without recording observations. A missing switch in Health alone cannot tell you whether a pane continued.

Development capture starts off. Vapor stores at most 8,192 observations in a private database under the local state directory. The report covers seven days. Reads and writes expire older observations. Session, Mission, harness, model, and client filters use identifiers hashed with a value specific to this capture period. The observation payload contains counts, times, and fixed outcomes. It excludes prompt text, commands, paths, and replies. Observations stay out of sync and product analytics.

```sh
vapor health development off
```

This stops capture, clears the measurement history, and invalidates pending writes from the previous capture period. It leaves your sessions and trails intact.
