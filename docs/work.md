# Keep a review through a handoff

Keep a reviewer’s finding with the commit it tested. In [Vapor 0.8.14](https://github.com/vaportown/vapor/releases/tag/v0.8.14), ask your agent in a session or a [mission](missions.md).

> Fix the upload retry. Have another session test two timeouts after one successful upload. Use Vapor to track the review. Stop at a reviewed draft.

Open the session or mission to see the first blocker and the next step. From your own terminal, list open requests on this computer.

```sh
vapor work
```

Inspect the commit and finding. Substitute your request number for `8`.

```sh
vapor work show 8
```

You can read closed requests, too. For earlier edits, append the oldest revision shown.

## Change who follows up

Use a [monitor](monitors.md) to wake a session when a build finishes. Choose a mission if you want a manager to decide what to do while you’re away.

From your terminal outside a session, find a destination in the same project.

```sh
vapor mission list
vapor sessions
```

Use the request number, current revision, and mission ID.

```sh
vapor work transfer 8 3 mission MISSION_ID
```

To hand it back, use the new revision and `session TASK_ID` from `vapor sessions`. The reviewer can’t take over. A paused mission stays paused. The review, waits, and required checks follow the request.

Only you can transfer a request, set or release a hold, or change required checks. Releasing a hold gives the agent no extra permissions.

### Follow up remotely

Use [SSH](https://man.openbsd.org/ssh.1) or [Rex](https://www.superlogical.com/rex/docs/linux/remote-access) to reach the computer running Vapor. In your own shell there, enter the project folder. Run `vapor work` and `vapor work show 8` again before making a change. A clone on your laptop has a separate list.

To withdraw access, end remote connections and revoke access in the operating system or Rex setup. Separately, transfer the request or replace the reviewer in Vapor. Changing the assignment leaves remote access alone.

## Ask for an independent review

In a test project, have the agent [start a request](../crates/vapor/src/guide.md#pick-up-a-request-after-a-wait).

```sh
vapor work start upload.retry "Prevent duplicate uploads" "Try a lost reply"
```

The agent runs `vapor work target` with the request number, revision, full commit ID, and another running session’s task ID. In 0.8.14, have it [message the reviewer](session-messaging-and-pr-shepherd.md) with the number.

Only the assigned session can answer with `vapor work review`. After a push, have the agent target the new commit for another review. To replace the reviewer or change the watched URL, run `vapor work target` yourself with the updated values.

If a Vapor edit loses its reply, repeat it from the same session. If the revision changed, read it before editing.

Before an authorized push, the agent can record it with `vapor work pending`. If the reply goes missing, check the remote branch before retrying. Record what happened with `vapor work resolve`. Until then, even cancellation is blocked.

## Require a project check

In a clean checkout of Vapor, review [the test and its control](field.md#replay-a-project-check) from your terminal.

```sh
vapor field checks mission.worker.wait
```

To require those tests, use a request number and revision from this project.

```sh
vapor work require 8 3 mission.worker.wait
```

Record the replay from your terminal on the intended commit. A replay in an agent session is advisory. If a cited Field decision changes, the agent must read and cite its replacement.

When the conditions pass, `vapor work finish` records the result and closes the request. The mission separately checks its brief and workers.

## Choose a stopping point

The remaining examples require matching [source builds](../README.md#build-from-source) of the CLI and service. Set the goal when the request starts.

```sh
vapor work start upload.fix "Prevent duplicate uploads" "Try a lost reply" --until reviewed
```

| Use | Before the agent can record a finish |
| --- | --- |
| `reviewed` | The assigned session passes the commit. Leave out the URL to stop at review. Adding it also requires passing checks or a merge. |
| `checks` | The review passes. Vapor sees passing required checks or a merge of that commit. A recorded failure blocks completion. |
| `merged` | The review passes. Vapor confirms the merge of that commit, records the merge commit ID, and sees no failing check. |

The goal stays fixed through transfers. For `checks` or `merged`, the author runs [`vapor land --no-merge`](landing.md) and appends the watched URL to `vapor work target`. No goal grants merge permission. Verify the current state on GitHub before acting.

A review assignment or transfer to an eligible session queues a notice. Use `vapor work show` to check delivery. The recipient acknowledges it by opening the request. If unavailable, choose another session.

## Find earlier work in a project

From your terminal in the project, look for a request key, a cited decision topic, a required check ID, an exact pull request URL, or a full commit ID.

```sh
vapor work find upload.retry
vapor work stats 7
```

The lookup includes closed requests. It matches the last review target and the recorded merge commit. For a file, start with `vapor field find --file src/upload.rs` and follow a decision topic to its requests. Append the last number for older matches. Agents see only their scope. A reviewer doesn’t get the owner’s history.

Counts include open work of any age. The seven days cover finishes, cancellations, and reviews requesting changes. Mean time to finish measures recorded completions. It can’t tell you whether the fix worked in use.

## Preview a handoff for another computer

In your own terminal, replace `8` with the request number.

```sh
vapor work share 8
```

This prints one Field note as JSON and uploads nothing. Check the topic, title, status, last update, and any goal or next step for private details before [saving it in Hosted Field](https://vapor.town/docs/field#transfer). The copy can’t receive updates or act on the request. Use the original computer to verify progress or make changes.
