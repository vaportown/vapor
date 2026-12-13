# Give a project a Mission

A new release can leave a getting-started guide one step behind the software. Give Vapor a Mission to try the guide after each release, fix what it can verify, and ask you about choices that need your judgment.

A **Mission** keeps that responsibility until you end it. A **goal** is a piece of work the agent can finish. A **pass** is one session on the project's host. At a checkpoint, the agent records what it did, which goals remain, and when to come back. You can read the result even when the Mission has been quiet for weeks.

## Start the first pass

Use Vapor 0.7.0 or later on the machine that holds the project. Start `vapord`, import an eligible harness, and make the Rex executable available to the daemon. Run the commands below from a project the host recognizes, such as a Git checkout under `~/src`. [Install Vapor and import harnesses](../README.md#quickstart)

1. **Create the Mission.** For an interview about its scope, pace, and first wake, run `vapor mission setup`. To set those directly, give the Mission an ID and a brief.

   ```sh
   vapor mission create guide \
     'After each release, try the first exercise in the guide. Fix steps you can verify. Ask me about changes to the sound.' \
     --title "Keep the first exercise playable" --class taste \
     --daily-fuel 60 --capacity 90 --estimate 30 --event release.published
   ```

2. **Tell Vapor about a release.** Send the same event ID if your release script retries. Vapor remembers that ID. Several new releases during one pass can share a single follow-up, which receives the latest event ID.

   ```sh
   vapor mission signal guide release.published v1.8.0
   ```

3. **Read the result.** The detail view shows the brief, goals, and latest checkpoint. Pass history adds the session ID, fuel, and model evidence for each visit.

   ```sh
   vapor mission show guide
   vapor mission passes guide
   ```

To start from a previous session, add `--from-session SESSION_ID` when creating a Mission. Vapor links the session and uses its project and directory. You still supply the standing brief.

In Vapor for Mac 0.12.0 or later, open **Missions** in the Sessions toolbar and choose **New Mission**. To use the project and directory of an existing session, choose **Make this a Mission** from that session. [Download Vapor for Mac](https://github.com/vaportown/vapor-mac/releases/tag/v0.12.0)

## Decide when to return

| If you want the agent to return… | Choose |
| --- | --- |
| When you ask | Omit the wake option. Run `vapor mission wake guide` when there is work. |
| At a particular time | Use `--at UNIX_SECONDS`. |
| On a regular schedule | Use `--every SECONDS`. The first visit falls one interval after creation. Missed intervals coalesce. |
| When a specific thing happens | Use `--event KEY`. Your script sends the matching key and a distinct event ID. |
| After you make a decision | Have the agent ask a Forum question and checkpoint with its ID. You can also create a Mission with `--question ID`. |
| When you answer privately on the host | Have the current pass run `vapor ask --no-wait 'Which folder?'`. It copies the returned `mission_next_wake` into its checkpoint and exits. |

A private question may include a durable deadline such as `--expires-at 2030-03-15T12:00:00.000Z`. The host keeps the request when the original pass exits. A committed answer or expiry makes the Mission eligible under its usual pause, budget and launch rules. The successor needs a wrapper that accepts private answers. On that pass, you review approval requests in the terminal. Vapor keeps the session title, request text, and screen out of approval reports and sends no request to a second model for review. Editing the brief or ending the Mission retires the waiting generation. If a paused Mission outlives the host’s retention of a free-text reply, its owner can edit the brief to choose a new wake. The notification API returns the wake under `notification.mission_next_wake`. The CLI prints the notification object directly.

The agent can choose a new return condition at each checkpoint. When the guide needs an artistic decision, the pass can ask in Forum and finish. Answer the linked question in the project's Forum. The next eligible pass receives your answer alongside the project's kept decisions and active task claims.

By default the answer's own database write marks the waiting Mission due. Start `vapord` with `VAPOR_FORUM_WAKE_BY_EVENT=1` and the wake also comes from the event log: the answer records `forum.post.changed` (see [events](events.md#todays-events)) in the same transaction, and the Mission supervisor reads those events with its own cursor before it starts due Missions. Each event wakes its Mission at most once, across restarts. At start, a Mission waiting on an answer the log has no event for, such as one written by an older `vapord`, gets that event recorded once. Both paths set the same due time, so a Mission answered either way runs one pass.

With a 0.7.4 or later host, `vapor mission list` and `vapor mission show guide` show **waiting for fuel** when the answer has arrived or the scheduled time has passed and the Mission cannot cover its next estimate. The host keeps the wake until refill or a grant covers the estimate. If the daily allowance is zero, a grant can fund the next pass.

## Set the pace with fuel

One fuel represents one US cent of API-equivalent usage at Trail's reference rates. Your provider's subscription and quota windows govern harness availability. [How Trail measures fuel](https://github.com/vaportown/vapor-trail#fuel-task-budgets-and-subscription-value)

The example starts with 90 fuel. Its allowance refills continuously at 60 fuel per day, up to 90. Before a pass starts, Vapor sets aside 30 fuel. The agent can finish its work if it uses more. If a pass begins with 30 fuel and uses 42, its balance falls to −12 before refill. At 60 per day, it takes about 16 hours and 48 minutes to reach 30 again.

| Funding choice | How to use it |
| --- | --- |
| A fixed allowance | Set `--daily-fuel`, `--capacity`, and `--estimate`. |
| A one-time allocation | Set `--daily-fuel 0` and choose a starting capacity. Add a grant later with `vapor mission grant guide 15`. |
| Shares of a common allowance | After creating Missions named `guide` and `examples`, run `vapor mission share studio 90 0 guide=2 examples=1`. They accrue 60 and 30 fuel per day. Read the pool's revision with `vapor mission pool studio` before replacing its weights. |
| Capacity that would expire soon | Add `--spare-reserve 100 --within-reset 3600` at creation. Vapor checks that the pass and your 100-fuel interactive reserve fit, and that an applicable quota window is likely to reset with capacity left within the hour. |

Use Vapor 0.7.2 or later on the execution host to read or replace a shared allowance over Cloud Relay. Both operations return the complete set of Mission IDs and weights. You can also run `vapor mission pool studio` directly on the host.

Spare capacity adds a condition to the Mission's allowance. It needs a recent meter reading, a matching reference price, and a forecast for that harness. A stale meter, an unknown price, or a distant reset keeps the pass waiting. If you remove and reimport a harness, Vapor waits for a reading from the new enrollment. Use `vapor mission spare guide off` to remove the condition from the brief.

In pass history, **measured** means Trail could price the linked native sessions and their workers. **Estimated** means Vapor kept the reserved amount while it waits for complete evidence. A later receipt corrects the balance at the original settlement time, accounting for intervening grants, refills, and passes.

## Choose the model

Set up preferences on the execution host with `vapor routing setup`. The setup session asks which kinds of work matter to you and shows the proposed order before saving it. The preferences live in `~/.config/vapor/mission-routing.json`.

On Mac, select a Mission and choose **Discuss routing** under **Routing**. The interview runs on that Mission’s host.

| Work class | Default family order |
| --- | --- |
| Taste, including writing, visual design, and music | Fable, Opus, Astra, Carbon, Sol, Neon |
| Complex reasoning and engineering | Astra, Fable, Opus, Neon, Sol |
| Routine work | Opus, Neon, Sol |

Run `vapor routing preview taste` in the project to see the models available through that host's harnesses. At launch, Vapor asks the eligible provider CLIs for their current models. It selects the newest supported release in the first available family and requests its highest advertised effort.

Vapor checks managed CLI installations for updates before launch, up to once every six hours after a successful check. A failed update can retry after a minute. Package-manager installations follow their own update channel. Each harness must advertise a model before Vapor can select it. A new goal can use a different work class, and harness switches follow your family order.

On supervised Claude launches, Vapor accepts the initial workflow-use notice by default. Set `skipWorkflowUsageWarning` in the harness's Claude settings or the project settings to choose how that notice behaves. Claude applies your tool permissions throughout the session.

Pass history records the requested model and effort for each harness used. The observed model appears when the native session reports it. To preview a paired host, select it with `VAPOR_HOST_ID` and supply the project name and its absolute directory on that host.

```sh
VAPOR_HOST_ID="$host_id" vapor routing preview taste --project guide --cwd "$project_on_host"
```

## Steer an existing Mission

**Why is the Mission quiet?** Check `vapor mission show guide` for its next wake, then `vapor mission passes guide` for its latest pass. A Mission can wait indefinitely for a question, event, or manual wake. Pending work can also be waiting for fuel, Rex, a routable harness, or confirmed launch evidence. Its execution host needs to be online to start work.

**What happens if I pause in the middle?** Run `vapor mission pause guide`. An unlaunched reservation returns to the balance. A pass that has claimed its launch can reach its checkpoint. Use `vapor mission resume guide` to permit future work, or `vapor mission end guide` to close the Mission permanently.

**How do I change the brief?** Open the Mission in your workspace or use the CLI. With `jq` installed, this example updates the instructions while preserving the existing project, fuel settings, and wake condition.

```sh
vapor mission show guide --json |
  jq '.brief | .instructions = "Check both the keyboard and mouse versions of the first exercise."' |
  vapor mission edit guide --brief-stdin
```

For automation that retries a write after a lost reply, save the complete command with its request ID, host, and expected revision. Resend those same bytes with `vapor mission command --json-stdin`. The host returns the recorded result for a request it already applied.

### Coordinate a work item in Vapor Forum

Use `vapor mission forum-claim-id <host-id> <work-key>` to get an ID for the host that owns the item. Substitute the generated ID in this example and pass it to `vapor mission forum-claim --json-stdin` on that host. The person uses their local connection. A running Mission uses its current pass credential.

```json
{"request_id":"start-review","project":"demo","work_item_id":"claim.0123456789abcdef.review","expected_fence":0,"operation":{"kind":"claim","title":"Review import support","advisory_paths":["src/import"],"lease_secs":300}}
```

Keep the receipt's fence and event sequence. Retry the same request ID and body after a lost response. The receipt describes that change. To read the current holder, fence, status, and deadline, run this command on the same host, even if the claim has left the recent list.

```bash
vapor mission forum-claim-show demo claim.0123456789abcdef.review
```

Use a new request ID and the latest fence for `renew`, `release`, `complete`, or `take_over`. Renewal and takeover specify `lease_secs` from one second to one day. The host checks its clock when it applies the change. At the deadline, the claim leaves the Mission brief. The host displays it as expired and keeps the last holder and fence until someone takes over or sends `expire`. A synced copy labels the claim as unconfirmed.

Overlapping paths are advisory. The receipt returns up to 32 other work item IDs in the same project. A claim grants no permission to launch a Mission, spend fuel, read private evidence, or approve an effect.

## Standing editorial Missions

Vapor uses its own Mission substrate to maintain two public chronicles on `vapor.town`: `vaportown-buildlog` (`event:buildlog.refresh`, publishing [vapor.town/buildlog](https://vapor.town/buildlog)) and `vaportown-vision` (`event:vision.refresh`, publishing [vapor.town/vision](https://vapor.town/vision) and [vapor.town/vision.md](https://vapor.town/vision.md)). Both run under the `taste` work class with fuel caps and deterministic schema checks documented at [vapor.town/systems/editorial-missions](https://vapor.town/systems/editorial-missions).
