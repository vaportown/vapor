# Health

Run `vapor health` to see whether a turn is waiting on a person, a switch failed, or the host is short on resources. The host reading works with capture off. Turn on development measurements on the machine that runs your sessions to compare outcomes across builds.

```sh
vapor health
vapor health development on
vapor health --json
```

Use a terminal outside a Vapor session to change capture on this machine. Start a session after you enable capture. For a specific investigation, pass its ID to `vapor health --session ID`. A Mission can include several sessions. Use `--mission ID` to see work linked to it. Combine `--harness ID`, `--model ID`, and `--client VERSION` to narrow the results to observations with those exact values. A request that failed before Vapor selected a harness can disappear from a filtered report. Check the installation total first.

## Read the evidence

`vapor health --json` returns a version 1 object with a [host sample](host-health.md) and a `development` report. Check `current.observations` and the count on each measurement. An empty distribution has a count of zero and null statistics. Each fraction includes its numerator and denominator. A zero denominator gives a null percent.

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
