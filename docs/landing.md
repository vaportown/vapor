# Watch a GitHub pull request

In a Vapor session, run these commands on the branch with the pull request. Vapor uses the GitHub CLI to find the request and watch its required checks.

```sh
vapor land --no-merge
vapor land --list
```

Pass the pull request number or full GitHub URL to select a different request. Use `vapor land --no-merge --wait` outside a wrapped session to wait for the result in the foreground. Before a merge, a confirmed check failure, conflict, blocked merge, or cancellation gives a nonzero exit. If Vapor learns of a merge and a failed check together, it reports both and exits with status 0 because the pull request merged.

When you use `--wait` in a Vapor session, the command confirms receipt of the result. If the daemon restarts before confirmation, it sends any pending notification to that session’s inbox. Starting a new conversation clears pending notifications from the previous one. You can still cancel the watch from that session with `vapor land --cancel <url>`.

Vapor stops watching an unmerged pull request after 24 hours, even while it waits for approval. It tells the watching sessions how to restart. Run `vapor land --no-merge <url>` to watch again. If you still have approval to merge the current commit, use `vapor land --merge <url>`.

For GitHub Enterprise, use the full URL to start, upgrade, or cancel a watch. For example, `vapor land --no-merge https://git.example/team/api/pull/7` watches the Enterprise pull request. A number with `--repo team/api` selects GitHub.com. If the same repository and number are already active on another host, Vapor leaves that watch alone. Check `vapor land --list` for the Enterprise host. Version 0.7.85 omits the host when cancelling. If active watches match that repository and number on multiple hosts, use the current client and the full URL.

If you upgrade from 0.7.85 with a watch on another code host, Vapor ends that watch at startup and tells the session why. Check the original host for any queued merge. Vapor can no longer withdraw it.

## Merge after review

In Vapor 0.8.14, a session or mission can [record an independent review](work.md#ask-for-an-independent-review) of one commit. That verdict stays in Vapor. It grants no permission to merge and does not submit a GitHub review. Check the head on GitHub before acting, especially after a push or a handoff.

On a new watch, `vapor land` requests a squash merge by default. Keep `--no-merge` until you have permission to merge and have reviewed the current commit. To upgrade that watch, run `vapor land --merge <url>` with the full HTTPS URL of the pull request.

A draft or a `hold` label prevents a merge. If checks fail, fix the problem on the same branch and review the new commit. Verify the merged commit on GitHub before reporting success.

Vapor waits for approval only when GitHub requires it. If a reviewer requests changes, Vapor won’t request a merge, even when reviews are optional. `vapor land --merge <url> --wait` explains why and exits with status 1. Vapor keeps watching and can request the merge once the reviewer approves or the request is dismissed. `--no-merge --wait` still reports the checks alone.

Vapor asks GitHub for checks by commit ID. If GitHub returns an incomplete list or checks for another commit, Vapor retries before it can request a merge. This requires a GitHub CLI that supports `gh api graphql --paginate --slurp`.

Each session registers for itself. You can join another session’s watch with `vapor land --no-merge <url>` without changing its merge request. If two sessions request a merge of the same pull request, both get the result. A mission session can request a merge when you or the project ask for one, including in the mission brief. Vapor records the request in the mission log. While a mission is [paused or at its limit](missions.md#see-what-a-mission-used), the result waits for its workers and arrives when the mission goes on.

Use `vapor land --cancel` to stop watching in this session. Other callers keep their watches and merge requests. If GitHub’s merge queue already has the pull request, take it out of the queue on GitHub to stop the merge. Vapor keeps watching until GitHub merges it or drops it from the queue. To cancel for everyone, run `vapor land --cancel <url>` from your own shell outside the session. Cancelling cannot undo a completed merge.

When the last caller who requested a merge stops watching, Vapor asks GitHub to withdraw its auto-merge and checks the result. Other sessions can keep watching the checks. Vapor remembers a pending withdrawal across a restart. A registration that was waiting for GitHub when you cancelled cannot restart the watch.

Vapor checks the ID of the GitHub event that enabled auto-merge. It withdraws its own request even after another push. If someone turned auto-merge off and on again, Vapor leaves the new request alone. If Vapor has no record of the event, check the pull request on GitHub. GitHub can still accept a change between the check and the withdrawal.

If GitHub doesn’t confirm the withdrawal, Vapor retries every 30 seconds until 120 attempts have failed. Time asleep doesn’t count. Then it warns the sessions still watching, or you if none remain. The pull request may still merge. To stop it, choose **Disable auto-merge** on GitHub or remove the pull request from the merge queue.

To [follow longer reviews](session-messaging-and-pr-shepherd.md), use `vapor prs track <url>`, `vapor prs list`, and `vapor prs sweep`. To watch a single GitHub Actions workflow run or schedule recurring check-ins across login and client switches, use [session monitors](monitors.md).

## Check a mission worker’s branch

If a worker watched a pull request, Vapor checks that its branch and worktree still point to the head commit GitHub reported at merge. Older watches that didn’t save the merged head keep both.

For a worker without a watch, Vapor checks whether the branch checked out in the mission folder contains the worker’s exact commit. Matching files alone don’t count. If Vapor can’t verify the merge, it keeps the worktree and branch and records why in the mission log.
