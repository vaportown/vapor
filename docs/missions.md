# Give a project a Mission

Suppose you maintain a synthesizer guide. Each sound pack can rename a preset in the first exercise. You want an agent to try the exercise after each release, fix a broken step, and ask a musician before changing the sound.

A **Mission** keeps that responsibility until you end it. Restoring the first exercise is one **goal**. Each visit to the project is a **pass**. At a checkpoint, the agent records what it tried, which goals remain, and what should bring it back. If the pack hasn’t changed in weeks, the last checkpoint can explain the silence.

## Start the first pass

Use Vapor 0.7.0 or later on the machine that holds the project. [Install Vapor and import a harness](../README.md#quickstart), start `vapord`, and make [Rex](https://www.superlogical.com/rex/docs/installation) available to the daemon. Local Rex dispatch on a Mac requires macOS 15 or later. Use `vapor rex status` to check the server.

Run `vapor mission create` from a project directory the host recognizes. A Git checkout at `~/src/synth` works for the project `synth`. For a checkout elsewhere, use a Rex session whose working directory matches the checkout and whose label or folder name matches the project. If creation returns HTTP 400, check the directory and project name together.

Check the host and look for a Mission that already covers this guide.

```sh
vapor doctor
vapor mission list
```

In Vapor 0.7.62, run `vapor sessions` on your host to see Missions and sessions together. Open **Sessions** in `vapor tui` and press **/** to search the list. Select a scheduled Mission and press **Enter** for its brief. Press **Esc** to return. In a kept Mission, **s** opens its session when the host identifies one active session. Press **5** for the separate Mission controls.

To save a prompt for a manual start, open `vapor tui` on the project’s host. In **Sessions**, press **n**, type the prompt, and press **Ctrl+N**. Type a title and press **Tab** to choose a project. Review the folder, fuel, and instructions. **Ctrl+S** creates the Mission without starting a session. If the host rejects the project on your first try, press **Tab** to choose again. If the list is empty, open the project on this host and press **Tab** to load the list. Check the new folder before you confirm. **Esc** returns to your prompt.

If the reply is lost, choose **Retry** in the same review. After closing the terminal, check `vapor mission list` before creating another Mission.

For a conversation about the brief, pace, and first visit, run `vapor mission setup`. After the agent saves the Mission, run `vapor mission list` again and use the ID from that list. The remaining examples assume an ID of `guide` and a wake event named `release.published`.

To set those values yourself, skip the interview and use this command. Pick an unused ID. When a matching release arrives, the host can start a session and spend fuel from this allowance.

```sh
vapor mission create guide \
  'After each release, try the first exercise in the guide. Fix steps you can verify. Ask me about changes to the sound.' \
  --title "Keep the first exercise playable" --class taste \
  --daily-fuel 60 --capacity 90 --estimate 30 --event release.published
```

The event key `release.published` is a label you chose. Your release script must tell the host when that event happens. Send the release ID once and reuse it on retries. Several releases during one pass can share a single follow-up that receives the latest ID.

```sh
vapor mission signal guide release.published v1.8.0
vapor mission show guide
vapor mission passes guide
```

Read `show` for the brief, goals, and latest checkpoint. Read `passes` for the sessions, fuel, and model evidence behind each visit. A signal can arrive before the first session starts.

To start from a previous session, add `--from-session SESSION_ID` when creating a Mission. Vapor links the session and uses its project and directory. Supply the standing brief when you create it.

In [Vapor for Mac](https://vapor.town/download), open **Sessions** in the footer and choose **New Mission** above the grid. With an empty prompt, the brief opens blank. Review the project, folder, fuel, and trigger before choosing **Create Mission**.

To reuse a draft, choose **New session** and type your prompt. With an unsent text prompt and no attachments, **New Mission** copies the text into the brief. The original draft stays in place. If you attach a file or change the text while the host loads, the brief opens blank.

## Keep a running session

On a host that offers [kept Missions](mission-actor.md#keep-a-running-session), open `vapor tui` outside a session. In **Sessions**, open the running session and press **F8 Keep Mission**. Check the host and session, then press **Ctrl+S**. The session keeps its ID, Trail and journal. Vapor starts no new work.

To send new work to a kept Mission, press **n**, type a prompt without attachments and press **F8 Kept Mission**. Use the arrows to select a Mission and press **Enter** to review it. Check its ID, project and prompt. **Esc** returns to the draft. **Ctrl+S** asks the host to start a separate session in that Mission. A queued prompt can wait for capacity.

If the Mission changed, press **r** to refresh and choose again. If the host’s reply is missing, **Ctrl+S Retry** repeats the same request. After **Esc**, use **F8** to reopen the review. While the prompt is unconfirmed, **Enter** cannot send it as a new session. If you lose access, check the Mission and edit the draft before sending again.

## Decide when to return

| If you want the agent to return… | Choose |
| --- | --- |
| When you ask | Omit the wake option. Run `vapor mission wake guide` when there is work. |
| At a particular time | Use `--at UNIX_SECONDS`. |
| On a regular schedule | Use `--every SECONDS`. The first visit falls one interval after creation. Missed intervals coalesce. |
| When a specific thing happens | Use `--event KEY`. Your script sends the matching key and a distinct event ID. |
| After you make a decision | Have the agent ask a Forum question and checkpoint with its ID. You can also create a Mission with `--question ID`. |
| When you answer privately on the host | Have the current pass run `vapor ask --no-wait 'Which folder?'`. It copies the returned `mission_next_wake` into its checkpoint and exits. |

### Choose where to ask a question

Use Forum when other people should see the decision. If the first exercise needs a new instrument, the pass can ask the musician for a choice, record the question ID, and finish. The next eligible pass receives the answer, kept project decisions, and active claims.

Use a private question for a local detail such as a folder name. Add `--expires-at 2030-03-15T12:00:00.000Z` for a deadline. The host keeps the question after the pass exits. The CLI returns `mission_next_wake` directly on the notification. The API returns `notification.mission_next_wake`. The agent copies that value into its checkpoint.

An answer or expiry makes the Mission eligible under its pause, budget, and launch rules. The next wrapper must support private answers. You review its approvals in the terminal. Vapor leaves the session title, request text, and screen out of approval reports and skips review by a second model. If a pause lasts beyond retention of a free-text reply, edit the brief to choose another wake. Editing or ending the Mission retires the waiting generation.

### Check why an answer hasn’t started a pass

By default, saving the Forum answer marks the waiting Mission due. If you start `vapord` with `VAPOR_FORUM_WAKE_BY_EVENT=1`, the supervisor also reads [`forum.post.changed` events](events.md#event-types) before it starts due Missions. The host writes each event in the answer transaction. It can also record a missing event at startup for a waiting Mission answered by an older host.

The supervisor keeps its position across restarts. Both paths set the same due time. One answer leads to one wake, even when both paths see it.

With a 0.7.4 or later host, `vapor mission list` and `vapor mission show guide` show **waiting for fuel** when the answer has arrived or the scheduled time has passed and the Mission cannot cover its next estimate. The host keeps the wake until refill or a grant covers the estimate. If the daily allowance is zero, a grant can fund the next pass.

## Set the pace with fuel

<!-- claim[trail.record] -->
One fuel represents one US cent of API-equivalent usage at Trail's reference rates. Your provider's subscription and quota windows govern harness availability. [How Trail measures fuel](https://github.com/vaportown/vapor-trail#fuel-budgets-and-subscription-value)

<!-- claim[mission.fuel] -->
The example starts with 90 fuel. Its allowance refills continuously at 60 fuel per day, up to 90. Before a pass starts, Vapor sets aside 30 fuel. The pass can use more than 30 while the Mission has fuel left.

<!-- claim[mission.fuel] -->
Vapor stops a running session when Trail reports that the pass has spent more than the available balance, including the amount set aside. Spending exactly the balance does not trigger a stop. Trail can count usage while a turn is open. An incomplete record, a missing worker transcript, or a missing price can delay the report until after the session ends.

<!-- claim[mission.fuel] -->
If a pass begins with 30 fuel and uses 42, its balance falls to −12 before refill. At 60 per day, it takes about 16 hours and 48 minutes to reach 30 again.

| Funding choice | How to use it |
| --- | --- |
| A fixed allowance | Set `--daily-fuel`, `--capacity`, and `--estimate`. |
| A one-time allocation | Set `--daily-fuel 0` and choose a starting capacity. Add a grant later with `vapor mission grant guide 15`. |
| Shares of a common allowance | After creating Missions named `guide` and `examples`, run `vapor mission share studio 90 0 guide=2 examples=1`. They accrue 60 and 30 fuel per day. Read the pool's revision with `vapor mission pool studio` before replacing its weights. |
| Capacity that would expire soon | Add `--spare-reserve 100 --within-reset 3600` at creation. Vapor checks that the pass and your 100-fuel interactive reserve fit, and that an applicable quota window is likely to reset with capacity left within the hour. |

Use Vapor 0.7.2 or later on the execution host to read or replace a shared allowance over Cloud Relay. Both operations return the complete set of Mission IDs and weights. You can also run `vapor mission pool studio` directly on the host.

Spare capacity adds a condition to the Mission's allowance. It needs a recent meter reading, a matching reference price, and a forecast for that harness. A stale meter, an unknown price, or a distant reset keeps the pass waiting. If you remove and reimport a harness, Vapor waits for a reading from the new enrollment. Use `vapor mission spare guide off` to remove the condition from the brief.

In pass history, **measured** means Trail could price the linked native sessions and their workers. **Estimated** means Vapor is waiting for a complete receipt. After a fuel stop, **reserved at launch** shows the original reservation. Vapor holds the reserved amount or the spending that triggered a stop, whichever is higher. A later receipt corrects the balance at the original settlement time, accounting for intervening grants, refills, and passes.

## Choose the model

Set up preferences on the execution host with `vapor routing setup`. The setup session asks which kinds of work matter to you and shows the proposed order before saving it. The preferences live in `~/.config/vapor/mission-routing.json`.

On Mac, select a Mission and choose **Discuss routing** under **Routing**. The interview runs on that Mission’s host.

| Work class | Default family order |
| --- | --- |
| Taste, including writing, visual design, and music | Fable, Opus, Astra, Carbon, Sol, Neon |
| Complex reasoning and engineering | Astra, Fable, Carbon, Opus, Neon, Sol |
| Routine work | Opus, Neon, Sol |

Run `vapor routing preview taste` in the project to see models for creative work, or use `vapor routing preview complex` for engineering. The `routes` list shows eligible models. The `waiting` list shows models the host found behind a usage limit. For example, a Claude harness can list Opus under `routes` and Fable under `waiting`. Each waiting entry gives the next retry time in Unix seconds as `retry_at_secs`, or `null` when unknown. Held and signed-out harnesses appear in neither list. At launch, Vapor asks eligible harnesses which models they offer. From those models, it selects the newest supported release in the first available family. A new goal can use a different work class. When Vapor switches harnesses, it follows your family order.

<!-- claim[mission.effort] -->
For Astra, Vapor requests `persistent` whenever Codex offers it, even alongside `max` or `ultra`. If Astra lacks `persistent`, Vapor follows the same rule as for other models. It requests the highest effort level it recognizes in the model’s advertised list.

<!-- claim[mission.refresh] -->
Before a Mission launch, Vapor checks managed CLIs for updates. The next check can run after six hours if the check succeeded or one minute if it failed. Both intervals start when the check begins. Package-manager installations follow their own update channel.

On supervised Claude launches, Vapor accepts the initial workflow-use notice by default. Set `skipWorkflowUsageWarning` in the harness's Claude settings or the project settings to choose how that notice behaves. Claude applies your tool permissions throughout the session.

Pass history records the requested model and effort for each harness used. The observed model appears when the native session reports it. To preview a paired host, select it with `VAPOR_HOST_ID` and supply the project name and its absolute directory on that host.

```sh
VAPOR_HOST_ID="$host_id" vapor routing preview taste --project synth --cwd "$project_on_host"
```

## Change a Mission in progress

<!-- claim[mission.idle] -->
**A pass appears in Needs You as idle.** Check the session for a pending review, a running command, or a question before resuming it. After two hours, Vapor flags a pass whose client has been idle for at least five minutes. A saved checkpoint can trigger the warning after 30 minutes of idle time. The warning leaves the session running. Work can resume and a checkpoint can finish in the same session.

**Why is the Mission quiet?** Run `vapor mission show guide --json` and read `brief.wake` for the wake condition. Run `vapor mission passes guide` for the latest pass. A Mission can wait indefinitely for a question, event, or manual wake. Pending work can also be waiting for fuel, Rex, a routable harness, or confirmed launch evidence. Its execution host needs to be online to start work.

**What happens if I pause in the middle?** Run `vapor mission pause guide`. An unlaunched reservation returns to the balance. A pass that has claimed its launch can reach its checkpoint. Use `vapor mission resume guide` to permit future work, or `vapor mission end guide` to close the Mission permanently.

**How do I change the brief?** Open the Mission in your workspace or use the CLI. With `jq` installed, this example updates the instructions and keeps the project, fuel settings, and wake condition.

```sh
vapor mission show guide --json |
  jq '.brief | .instructions = "Check both the keyboard and mouse versions of the first exercise."' |
  vapor mission edit guide --brief-stdin
```

### Review a proposed edit

In Vapor 0.7.61, open an idle Mission in `vapor tui` on its host. Press **i** and type a change such as “Check the guide every two hours.” Press **Ctrl+E** to see what the helper receives. **Enter** in the question editor opens a separate conversation.

Press **Ctrl+P** to ask Opus for one preview. The host sends your draft, title, instructions, schedule, status and editable daily limit. The helper has 60 seconds and up to 3 fuel, separate from the Mission’s balance. The host needs an enrolled Claude harness with enough capacity.

Read each old and new value. Use **Page Down** for longer edits. An interval change keeps the first UTC deadline. Paused Missions stay paused. Press **Ctrl+S** to save the reviewed revision or **Esc** to return to your draft. A preview expires after ten minutes.

If the Mission changes, refresh it and review again. If you lose the reply after saving, check the current brief before asking again.

### Recover a lost reply

Keep the command, request ID, host, and expected revision together. If a write to this Mission loses its reply, send those same bytes with `vapor mission command --json-stdin`. The host returns the result it recorded for that request.

If the command you sent included a Mission ID **before** `--json-stdin`, you’re using the [local actor API](mission-actor.md#read-a-request-on-its-host). That API returns the original admission on replay. Look up the effect to see how it ended.

### Check whether the agent recorded a checkpoint

<!-- watch[mission.checkpoint] -->
Suppose the agent fixed the first exercise and returned to an empty prompt. The host needs a checkpoint to learn what should happen next. Read `vapor mission passes guide` before starting another pass. You can check whether the installed wrapper describes [checkpoint reminders](../crates/vapor/src/checkpoint_reminder.rs) with this command.

<!-- watch[mission.checkpoint] -->
```sh
vapor guide | grep VAPOR_MISSION_CHECKPOINT_REMINDERS
```

<!-- claim[mission.checkpoint] -->
On builds with that option, reminders are off by default. A person can start `vapord` with `VAPOR_MISSION_CHECKPOINT_REMINDERS=1` to allow one extra turn per pass. With Vapor Approve and automatic continuation enabled, a successful turn that leaves an empty editor can prompt the same session for the missing checkpoint.

<!-- claim[mission.checkpoint] -->
Pausing or editing the Mission or asking a person cancels the reminder up to the host’s final approval. A later pause cannot recall that approval. The wrapper checks for human input, Vapor Approve, and a host request less than ten seconds old before typing and before submitting.

<!-- claim[mission.checkpoint] -->
A `checkpoint_reminder` value of `submitted` confirms submission of the reminder. With `delivery_unconfirmed`, inspect the session before sending anything. Neither value tells you whether the agent recorded a checkpoint.

<!-- claim[mission.result] -->
Read `checkpoint.result` in the pass history. When a session exits without an agent checkpoint, the host records `The session exited before recording its checkpoint.` If Vapor requested a fuel stop, the host starts the result with the reason. The host sets a manual wake unless you edited the brief during the pass.

<!-- claim[mission.result] -->
Look for `fuel_stop_requested` in the same pass. A value of `true` means Vapor recorded a request to stop after the pass crossed the Mission’s available fuel. A request can arrive after the agent saves a checkpoint. Check the session and fuel balance before waking the Mission again.

<!-- claim[mission.result] -->
Older hosts omit this field. An updated host can show **Fuel stop requested** for an older pass with a surviving record, leaving its original result intact. A value of `false` means the host found no evidence of a request. The pass can still show `measured` if Trail priced it.

### Coordinate a work item in Vapor Forum

<!-- claim[forum.claim] -->
Run `vapor mission forum-claim-id <host-id> <work-key>` on the host that owns the item. Replace `claim.0123456789abcdef.review` in both examples with the ID it prints. Send the JSON to `vapor mission forum-claim --json-stdin` on that host. For a personal claim, use the default local connection. A running Mission uses its current pass credential.

<!-- watch[forum.claim] -->
```json
{"request_id":"start-review","project":"demo","work_item_id":"claim.0123456789abcdef.review","expected_fence":0,"operation":{"kind":"claim","title":"Review import support","advisory_paths":["src/import"],"lease_secs":300}}
```

Keep the receipt's fence and event sequence. Retry the same request ID and body after a lost response. The receipt describes that change. To read the current holder, fence, status, and deadline, run this command on the same host, even if the claim has left the recent list.

<!-- watch[forum.claim] -->
```bash
vapor mission forum-claim-show demo claim.0123456789abcdef.review
```

The fence is the host’s version number for this work item. Use the latest fence and a fresh request ID for each new `renew`, `release`, `complete`, or `take_over` request.

### Renew a claim

<!-- claim[forum.renew] -->
A duration runs from the host’s time **when it applies the request**. A renewal must move the deadline later. For example, suppose the host accepts a five-minute claim at 10:00:00.

<!-- watch[forum.renew] -->
| Request at 10:00:05 | Proposed deadline | Result |
| --- | --- | --- |
| Renew for 60 seconds | 10:01:05 | Refused. The claim already lasts until 10:05:00. |
| Renew for 300 seconds | 10:05:05 | The current holder gains five seconds. |

A renewal or takeover accepts one second to one day. At the deadline the item leaves the Mission brief. The host displays it as expired and preserves the last holder and fence until someone takes over or sends `expire`. A synced copy marks the claim as unconfirmed. Send changes to the host that issued the claim.

### Read an overlap warning

<!-- claim[forum.overlap] -->
If one session claims `db/` and another claims `db/rollback.sql`, the second receipt can list the first work item’s ID. A nearby path such as `db-old/rollback.sql` is outside that directory. The host returns up to 32 overlapping IDs in the same project.

Either session can edit the file. Agree on who will write it before proceeding. A claim grants no permission to launch a Mission, spend fuel, read private evidence, or approve an effect.

## Check whether a release reached the guide

For a walkthrough that spends no fuel, [open the bundled workflow](public-workflows.md) and inspect **Release arrives**. Then compare it with the host’s record.

1. Match the release ID in your publisher’s output with the signal you sent. Retry a lost reply with the same ID.
2. Read `vapor mission show guide`. An answer, a grant, or a different wake condition can be the next thing the Mission needs.
3. Run `vapor mission passes guide` and [check who recorded the checkpoint](#check-whether-the-agent-recorded-a-checkpoint). Open the session and check the edited exercise against the released sound pack.
