# Watch a GitHub pull request

In a Vapor session, run these commands on the branch with the pull request. Vapor uses the GitHub CLI to find the request and watch its required checks.

```sh
vapor land --no-merge
vapor land --list
```

Pass the pull request number or full GitHub URL to select a different request. Use `vapor land --no-merge --wait` outside a wrapped session to wait for the result in the foreground. Before a merge, a confirmed check failure, conflict, blocked merge, or cancellation gives a nonzero exit. If Vapor learns of a merge and a failed check together, it reports both and exits with status 0 because the pull request merged.

GitHub can hold a fork workflow before the first check appears. If Vapor reports `action_required`, inspect the workflow on GitHub. The `--wait` command exits with status 1. Vapor keeps watching the commit and leaves workflow approval to GitHub.

A check can also end by asking for action. Vapor names it to the session and keeps watching, and `--wait` exits with status 1. Open the check to see what it needs. If it asks for a change, such as a missing sign-off, fix the commits and push to the same branch. If it waits for approval, as Google Cloud Build can for a pull request from a fork, leave that to a maintainer. Vapor requests no merge while the check asks. If the check runs again and isn’t required, the merge doesn’t wait for its result.

When you use `--wait` in a Vapor session, the command confirms receipt of the result. If the daemon restarts before confirmation, it sends any pending notification to that session’s inbox. Starting a new conversation clears pending notifications from the previous one. You can still cancel the watch from that session with `vapor land --cancel <url>`.

When required checks pass on a pull request labeled `hold`, Vapor can tell the watching session what blocks merging. If you requested a merge on a draft, Vapor can report the draft, too. It sends one blocker notice per commit and destination before the first merge attempt. A blocking review takes priority. A checks-only watch can report passing checks separately when the hold clears.

Check the prerequisite in the pull request. For example, if the change depends on a package feed, check who publishes it and whether the feed is live. Passing checks alone cannot answer either question.

After 20 minutes on the same commit, a checks-only watch on a passing draft or held change checks every five minutes once all jobs finish. Joining the watch requests a fresh poll. Vapor stops watching an unmerged pull request after 24 hours, even while it waits for approval. Check the original goal before restarting with `vapor land --no-merge <url>`. After review and approval, use `vapor land --merge <url> --head <reviewed-commit> --base <branch>`.

For GitHub Enterprise, use the full URL to start, upgrade, or cancel a watch. For example, `vapor land --no-merge https://git.example/team/api/pull/7` watches the Enterprise pull request. A number with `--repo team/api` selects GitHub.com. If the same repository and number are already active on another host, Vapor leaves that watch alone. Check `vapor land --list` for the Enterprise host. When the same repository and number appear on multiple hosts, use the full URL to cancel the right watch.

If a saved watch points to an unsupported host, Vapor ends the watch at startup. Check that host for a queued merge and cancel it there if needed.

## Choose where a session stops

From your own shell outside a Vapor session, save a stopping point for one destination. For example, ask sessions to get an independent review and leave a draft open.

```sh
vapor land preference https://github.com/example/api main review
```

Choose `local` for local work, `draft` for a draft, `review` for a reviewed draft, `checks` for an open pull request with passing checks, or `merge` to request a merge after review and approval. Use `clear` to remove the preference. Vapor stores it on this device for the exact GitHub host, repository, and case-sensitive base branch.

A session can check the destination before publishing and verify the live base and head after pushing, from any folder.

```sh
vapor land preference https://github.com/example/api main
vapor land preference https://github.com/example/api/pull/7
```

In a session, the reply explains the next step. `preference none` means you have no saved stopping point for that destination. An agent follows the steps you or the project's rules already authorized without asking again, even in a public repository. For example, a project can require a draft pull request, independent review, and passing checks before a merge. A request to keep this change local takes priority. A saved preference grants no permission to merge, release, or deploy.

When the saved preference stops before merge, Vapor refuses new merge requests from sessions and your own shell. Change or clear the preference before requesting a merge. Publishing and review depend on the agent following your instructions. Changing the preference leaves active watches and queued merges alone.

## Merge after review

A session or mission can [record an independent review](work.md#ask-for-an-independent-review) of one commit. That verdict stays in Vapor. It grants no permission to merge and does not submit a GitHub review. Check the head on GitHub before acting, especially after a push or a handoff.

A new watch follows checks by default. To request a squash merge after approval, run `vapor land --merge <url> --head <reviewed-commit> --base <branch>` with the full HTTPS URL and commit ID. Vapor verifies both values against GitHub. If you omit `--head` or `--base`, Vapor uses the value GitHub reports at registration.

If you update Vapor with a watch that lacks a reviewed commit or base, Vapor keeps watching the checks. It withdraws the old request and attempts to cancel any auto-merge it queued. Check GitHub before requesting a merge again.

When Vapor sees a new head or base, it keeps watching checks and drops the merge request. It tries to withdraw any auto-merge it queued. GitHub can accept a change between a check and a request or withdrawal. Check the queue on GitHub before requesting another merge.

A draft or a `hold` label prevents a merge. If checks fail, fix the problem on the same branch and review the new commit. Verify the merged commit on GitHub before reporting success.

Vapor waits for approval only when GitHub requires it. If a reviewer requests changes, Vapor won’t request a merge, even when reviews are optional. `vapor land --merge <url> --head <reviewed-commit> --base <branch> --wait` explains why and exits with status 1. Vapor keeps watching and can request the merge once the reviewer approves or the request is dismissed. `--no-merge --wait` still reports the checks alone.

Vapor asks GitHub for checks by commit ID. If GitHub returns an incomplete list or checks for another commit, Vapor retries before it can request a merge. This requires a GitHub CLI that supports `gh api graphql --paginate --slurp`.

Each session registers for itself. You can join another session’s watch with `vapor land --no-merge <url>` without changing its merge request. If two sessions request a merge of the same pull request, both get the result. A mission session can request a merge when you or the project ask for one, including in the mission brief. Vapor records the request in the mission log. While a mission is [paused or at its limit](missions.md#see-what-a-mission-used), the result waits for its workers and arrives when the mission goes on.

Use `vapor land --cancel` to stop watching in this session. Other callers keep their watches and merge requests. If GitHub’s merge queue already has the pull request, take it out of the queue on GitHub to stop the merge. Vapor keeps watching until GitHub merges it or drops it from the queue. To cancel for everyone, run `vapor land --cancel <url>` from your own shell outside the session. Cancelling cannot undo a completed merge.

When the last caller who requested a merge stops watching, Vapor asks GitHub to withdraw its auto-merge and checks the result. Other sessions can keep watching the checks. Vapor remembers a pending withdrawal across a restart. A registration that was waiting for GitHub when you cancelled cannot restart the watch.

Vapor checks the ID of the GitHub event that enabled auto-merge. It withdraws its own request even after another push. If someone turned auto-merge off and on again, Vapor leaves the new request alone. If Vapor has no record of the event, check the pull request on GitHub. GitHub can still accept a change between the check and the withdrawal.

If GitHub doesn’t confirm the withdrawal, Vapor retries every 30 seconds until 120 attempts have failed. Time asleep doesn’t count. Then it warns the sessions still watching, or you if none remain. The pull request may still merge. To stop it, choose **Disable auto-merge** on GitHub or remove the pull request from the merge queue.

To [follow longer reviews](session-messaging-and-pr-shepherd.md), use `vapor prs track <url>`, `vapor prs list`, and `vapor prs sweep`. For one GitHub Actions run, use a [monitor](monitors.md) to wake this conversation or a [mission](missions.md#choose-what-wakes-the-mission) for a report after it closes.

## Check a mission worker’s branch

If a worker watched a pull request, Vapor checks that its branch and worktree still point to the head commit GitHub reported at merge. Older watches that didn’t save the merged head keep both.

For a worker without a watch, Vapor checks whether the branch checked out in the mission folder contains the worker’s exact commit. Matching files alone don’t count. If Vapor can’t verify the merge, it keeps the worktree and branch and records why in the mission log.
