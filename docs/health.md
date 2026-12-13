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

## Capture an example

Capture starts off. To investigate a problem you can reproduce, use a terminal outside a Vapor session on that machine.

```sh
vapor health development on
```

Start a new session, reproduce the issue, and read `vapor health --json` again. Enabling capture can’t recover observations from an earlier run. [Turning it off clears the history](#control-local-capture).

Start with the report for the whole installation. Then choose a narrower view. Replace each placeholder with the value from your run.

| Question | Command |
| --- | --- |
| What happened to one session? | `vapor health --session ID` |
| What did Vapor measure across a Mission’s sessions? | `vapor health --mission ID` |
| How did this combination perform? | `vapor health --harness ID --model ID --client VERSION` |

Filters match exact values. A launch can fail before Vapor selects a harness. Filtering by harness would hide that failure.

## Read the evidence

Each stage answers a different question. A wrapper can attach before the first token arrives, and a person can decline an approval after a successful review.

| Question | What to inspect in `development.current` |
| --- | --- |
| Why did I have to intervene? | `approvals.autonomy` counts automatic approvals out of automatic approvals plus requests that reached a person in Auto. Check `causes` for the reason. Review time and time waiting for a person have separate distributions. A declined request can be a correct decision. `technical_failure` counts faults in attempted reviews. |
| Where did the turn spend time? | `work` groups observed working intervals into tool activity, thinking, and unknown work. Both shares use all three groups. Idle time and approval waits sit outside those intervals. The markers describe what a client displayed. They cannot measure accelerator utilization or prove that an external tool blocked the model. |
| Did the session continue after a switch? | `switches` tracks attempts, selection, preparation, and admission. Its failure rate uses failed and continued switches. Inspect exhaustion, withdrawal, and unconfirmed outcomes separately. For automatic and manual sign-in changes, compare authentication and verification times. The total includes saving or restoring the sign-in and sending any notice. Check whether Vapor found the requested sign-in after the change. |
| How long did delivery take? | `dispatches` separates admission, pane startup, wrapper startup, and observed model output. A wrapper can attach before a model responds. Local CLI submissions can also supply a client timestamp. Use both bounds where the native clock has limited precision. A rejected prompt and an unconfirmed launch stay separate from a confirmed failure. |
| How fast did output arrive? | `output` includes the client's time to first token when available. For supported Codex records, message token counts and their generation intervals give tokens per second. `effective_api_tokens_per_second` uses API elapsed time for measured summary requests. Compare each series to itself. |
| How much fuel went to summaries? | `fuel` compares priced summary calls with measured Mission work. `system_share_of_classified` excludes unclassified receipts. `coverage` describes classifications among captured receipts. Estimates, unmetered routing, and sessions without a measured receipt cannot establish a share of total installation spend. |

Vapor reads timing data from a Codex conversation while the client holds its file open. It samples on the background timer and when the client returns to idle. A client that exits before the sample, two writers in the same profile, or a missing timing field can leave a turn out of a distribution. If storage is busy, the session continues and the sample can be lost.

## Compare builds

Vapor groups measurements by the version and build revision of the process that observed the outcome. A daemon finishing an older session can write to its own window after an update. A build compiled without a revision uses `local` for that version.

`previous` selects the preceding retained build with matching observations in the order Vapor first observed each build. The two windows contain the full results for the selected filters. `comparisons` takes equal counts of the latest observations in each shared harness, model, and client group. Dispatch failure uses the full mix because a failed launch can lack those identifiers. That comparison is omitted when a filter would remove these failures.

With fewer than 20 matched observations per build, Vapor reports too few samples. With more data, it compares approximate intervals for the median latency or failure rate. Inspect the sample counts and the individual stages before acting on a regression. Repeated calls on the same machine can share a bottleneck. A signal never changes a route, approval setting, or installed build.

## Control local capture

Development capture starts off. Vapor stores at most 8,192 observations in a private database under the local state directory. The report covers seven days. Reads and writes expire older observations. Session, Mission, harness, model, and client filters use identifiers hashed with a value specific to this capture period. The observation payload contains counts, times, and fixed outcomes. It excludes prompt text, commands, paths, and replies. Observations stay out of sync and product analytics.

```sh
vapor health development off
```

This stops capture, clears the measurement history, and invalidates pending writes from the previous capture period. It leaves your sessions and trails intact.
