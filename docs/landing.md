# Landing

`vapor land` hands a pushed pull request to `vapord`, so the agent that pushed it can end its turn instead of sitting in `gh pr checks --watch`. The daemon reads the checks on a schedule, types one line into the session when a check fails, queues the squash merge when the required checks pass, and types one line when the pull request merged.

Run it inside a session that `vapor claude`, `vapor codex`, or `vapor agy` wraps, after pushing:

```console
$ gh pr create --fill
https://github.com/vaportown/vapor/pull/84
$ vapor land
vapord is watching https://github.com/vaportown/vapor/pull/84 and queues the merge when the required checks pass.
End your turn. A line arrives in this session if a check fails and when the pull request merges.
```

When a check fails, the session receives a line such as this at its next empty prompt:

```text
Vapor landing: the check Required failed on pull request #84 at commit 358e171. The end of its log is in /home/you/.local/state/vapor/landings/l-5f1c0a2b9e3d4471/358e171-Required.log. Fix it and push. Vapor watches the new commit.
```

The agent reads the file, fixes the failure, and pushes. The daemon sees the new head commit and watches its checks from the start. When the pull request merges, the session receives `Vapor landing: pull request #84 merged.`

## Commands

```console
$ vapor land [<number> | <url>] [--repo <owner/name>] [--no-merge]
$ vapor land --list
$ vapor land --cancel [<number> | <url>] [--repo <owner/name>]
```

- With no argument, the pull request is the one `gh pr view` finds for the branch in the current folder. A `github.com` pull request URL names the repository and the number without asking `gh`. A number takes the repository from `--repo`, or from the current folder.
- `--no-merge` watches and reports the checks and queues no merge. Registering the same pull request again without it switches merging on.
- `--list` prints each landing on this host with its phase and how many checks passed.
- `--cancel` stops watching. With no argument it cancels the one running landing; with several running, name one. A merge the forge already holds stays queued there: run `gh pr merge --disable-auto <number>` to withdraw it.

`vapor land` exits with an error and one sentence of advice when it runs outside a Vapor session, when the daemon is not running, and when the daemon cannot read the pull request with `gh` (not installed, not signed in, or no access to the repository). The daemon reads the pull request once before it accepts a landing, so that failure arrives while the agent is in its turn.

## What the agent does after running it

End the turn. Do not poll the checks, and do not run `gh pr merge`. Three kinds of line can arrive later, each starting with `Vapor landing:`:

- A check failed. Read the log file the line names, fix the failure, and push to the same branch. Do not run `vapor land` again: the landing follows the new commit.
- The pull request merged. Nothing is left to do for it.
- The landing stopped without merging: no check ran within five minutes of a commit, or the forge refused the merge three times. The line says which, and the merge is yours to decide.

If `vapor land` fails, fall back to `gh pr checks <number> --watch`.

### For agents

Copy this paragraph into a repository's `AGENTS.md`:

> After pushing a pull request from a Vapor session, run `vapor land` and end your turn instead of watching the checks. Vapor messages this session if a check fails, with the path of a file holding the end of the failed log, and when the pull request merges. Fix a reported failure and push to the same branch; do not run `vapor land` again or merge the pull request yourself. If `vapor land` fails, fall back to `gh pr checks --watch`.

## Phases

Each registered session's record carries the landing in its `vapor.landing` facet, and Vapor's session lists show a session whose landing is `checking`, `failed`, or `merging` under Working, since it waits on the landing and not on you.

| Phase | Meaning | Leaves when |
| --- | --- | --- |
| `checking` | The daemon watches the checks of the head commit. | A check fails, the merge is queued, or the pull request merges or closes. |
| `failed` | A check failed or was cancelled on the head commit, and the session was told. | A new head commit is pushed. |
| `merging` | The merge is queued on the forge. | The pull request merges, or a new commit is pushed. |
| `advisory` | The pull request merged while checks that are not required run. Lasts at most three hours. | Those checks end. A failure among them is reported once. |
| `merged` | The pull request merged. Final. | |
| `abandoned` | The pull request closed without merging, the landing was cancelled, 24 hours passed, or no check ran. Final. | |

## When the merge is queued

The daemon queues the merge with `gh pr merge <number> -R <owner/name> --squash --auto --match-head-commit <sha>`, where `<sha>` is the head commit whose checks it read. That is the only call it makes that changes anything on the forge. It makes the call when all of these hold on one read:

- The pull request is open, is not a draft, carries no `hold` label, and has no merge queued.
- No check on the head commit failed or was cancelled, required or not.
- Every check the repository requires passed or was skipped.
- When the repository requires no checks, the landing is the only gate: every check that belongs to a workflow passed on two reads in a row, and there is at least one. A commit with no checks at all is never merged, and after five minutes the landing stops and says so.

The head commit is read before the checks and again after them when every check passed. A commit that moved in between merges nothing on that read.

## How the forge is read

The daemon runs the `gh` command you are signed in to, with a 20-second limit per call. It polls a head commit every 20 seconds for five minutes, every 30 seconds until 20 minutes, and every minute after, and at most four landings read the forge at once.

A read that fails (no network, an expired sign-in, output the daemon cannot parse) changes nothing: it is never taken for a failed check or a passed one. The daemon waits 30 seconds and doubles the wait up to 10 minutes while reads keep failing.

The state of each landing is stored in Vapor's database before the next read, after its effects are carried out. A daemon that stops and starts again resumes each landing where it was: a line already sent is not sent twice, and a merge already queued is at most asked for again with the same commit.

## What reaches the session

A line typed into a session is one of five fixed sentences. The parts that vary are the pull request number, seven hex digits of the commit, the check's name reduced to ASCII letters, digits, `.`, `_`, and `-`, and the path of the log file. Text from a check's log, a pull request's title, or a label never enters a line, because anyone who can push to the pull request controls that text.

The log file holds the last 100 lines of the failed job's log, with control characters removed, cut to 16 KiB. It is written under `~/.local/state/vapor/landings/<landing-id>/` and is readable only by your user. A check that is not a GitHub Actions job has no log to save, and the line says to run `gh pr checks` instead.

Lines go to the newest registered session that is running. When none is, the landing's detail reads `no live session to message`, and Vapor starts no session to receive it. The line waits for an empty prompt and is typed by the session's own wrapper, under the same guards as its other automatic input.

## Routes

The routes are served on this host only. Cloud Relay refuses them with 403.

| Route | Does |
| --- | --- |
| `POST /v1/landings` | Registers a pull request. Body: `{"repo": "owner/name", "pr": 84, "url": "https://github.com/owner/name/pull/84", "session_id": "<VAPOR_SESSION_ID>", "merge": true}`. Answers `{"landing": {...}, "created": true}`; `created` is `false` when the session joined a running landing. 400 for a repository, number, or URL a landing does not take, 404 for a session the daemon does not know, 502 when `gh` cannot read the pull request. |
| `GET /v1/landings` | Lists this host's landings, the newest first. |
| `DELETE /v1/landings/{id}` | Cancels a landing and answers with it as it is left. 404 for an unknown id. |

A landing in a list looks like this:

```json
{
  "id": "l-5f1c0a2b9e3d4471",
  "repo": "vaportown/vapor",
  "pr": 84,
  "url": "https://github.com/vaportown/vapor/pull/84",
  "phase": "checking",
  "checks_passed": 3,
  "checks_total": 5,
  "merge": true,
  "head_sha": "358e17197113fa771505ce3090e2b855d7c1ee9a",
  "sessions": ["3f0c2d1e"],
  "created_at_secs": 1796750000,
  "updated_at_secs": 1796750040
}
```

## Limits

- GitHub only, on `github.com`, through `gh`. A pull request on GitHub Enterprise Server or another forge is refused.
- The merge is always a squash merge with auto-merge. A repository that does not allow auto-merge refuses it: after three refusals for one commit the session is told, and the landing keeps watching without merging.
- A queued merge belongs to the forge. If a commit is pushed after the merge is queued, GitHub decides whether the queued merge stays; the landing shows `checking` for the new commit and reports its failures, and it does not withdraw the merge.
- The landing does not follow the merge commit's checks on the base branch.
- The daemon learns of a failure at its next read, up to a minute after the check ends.
- A session started outside Vapor cannot be messaged, so `vapor land` refuses to run there.
- Lines are delivered at least once to a running wrapper. A session that ended does not receive lines sent after it.
