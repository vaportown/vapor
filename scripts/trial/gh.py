# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""A stand-in for GitHub's `gh`, which never talks to anybody. ~/.trial/prs.json holds the pull requests, and a merge changes
them there, also one that waits for the checks. Each has a state, a commit, and checks with a name, a result (pending, pass, or fail), and a run.

0.7.85 asks with `pr view`, `pr checks`, and `pr merge`. 0.8.0 asks for checks, reviews, and the merge with GraphQL. Both see
the same pull request. Each call goes into ~/.trial/logs/gh.jsonl."""
import contextlib, fcntl, json, os, sys, time
from pathlib import Path

ARGS = sys.argv[1:]
RESULTS = {"pass": "SUCCESS", "fail": "FAILURE"}


@contextlib.contextmanager
def pulls(trial):
    """The pull requests of this home. Nobody else changes them meanwhile."""
    with open(trial / "prs.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        file = trial / "prs.json"
        prs = json.loads(file.read_text()) if file.exists() else {}
        yield prs
        for pr in prs.values():
            if pr["state"] == "OPEN" and pr.get("auto") and ready(pr):
                pr.update(state="MERGED", auto=None)
        # When the daemon starts again, its `gh` can be ended at any moment, and nobody may find half a file then.
        new = file.with_suffix(".new")
        new.write_text(json.dumps(prs))
        new.replace(file)


def option(name):
    return ARGS[ARGS.index(name) + 1] if name in ARGS else None


def fail(why):
    print(why, file=sys.stderr)
    sys.exit(1)


def now():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def ready(pr):
    return all(check["result"] == "pass" for check in pr["checks"])


def link(check):
    return f"https://github.com/acme/door/actions/runs/{check['run']}/job/{check['run']}1"


def view(number, pr):
    """A pull request with the names that both `pr view` and GraphQL use."""
    auto = pr.get("auto") and {"enabledAt": pr["auto"], "enabledBy": {"login": "ana"}, "mergeMethod": "SQUASH"}
    return {"id": f"PR_{number}", "number": int(number), "title": "Paint the door", "url": f"https://github.com/acme/door/pull/{number}",
            "state": pr["state"], "isDraft": False, "headRefOid": pr["sha"], "baseRefName": pr.get("base", "main"), "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN" if ready(pr) else "BLOCKED", "reviewDecision": None, "autoMergeRequest": auto, "isInMergeQueue": False,
            "author": {"login": "ana"}, "updatedAt": now()}


def page(nodes):
    return {"totalCount": len(nodes), "pageInfo": {"hasNextPage": False, "endCursor": None}, "nodes": nodes}


def merge(pr, sha, auto):
    if sha not in (None, pr["sha"]):
        fail("GraphQL: Head branch was modified. Review and try the merge again.")
    if ready(pr):
        pr.update(state="MERGED", auto=None)
    elif auto:
        pr["auto"] = now()
    else:
        fail("Pull request is not mergeable: the base branch policy prohibits the merge.")


def graphql(prs):
    given = dict(ARGS[i + 1].split("=", 1) for i, a in enumerate(ARGS) if a in ("-f", "-F"))
    query = given["query"]
    number = given.get("number") or given["pr"].removeprefix("PR_")
    pr = prs.get(number) or fail("GraphQL: Could not resolve to a PullRequest")

    def whole():
        event = [{"__typename": "AutoSquashEnabledEvent", "id": f"ASE_{number}", "createdAt": pr["auto"]}] if pr.get("auto") else []
        return {**view(number, pr), "labels": page([]), "latestReviews": page([]), "timelineItems": {"nodes": event}}
    if "enablePullRequestAutoMerge" in query:
        if given["sha"] != pr["sha"]:
            fail("GraphQL: Head sha didn't match expected head oid. (enablePullRequestAutoMerge)")
        if ready(pr):
            fail("GraphQL: Pull request Pull request is in clean status (enablePullRequestAutoMerge)")
        pr["auto"] = now()
        return {"data": {"enablePullRequestAutoMerge": {"pullRequest": whole()}}}
    if "statusCheckRollup" in query:
        runs = [{"__typename": "CheckRun", "name": check["name"], "status": "COMPLETED" if check["result"] in RESULTS else "IN_PROGRESS",
                 "conclusion": RESULTS.get(check["result"]), "startedAt": "2026-12-01T00:00:00Z", "detailsUrl": link(check), "isRequired": True,
                 "checkSuite": {"workflowRun": {"event": "pull_request", "workflow": {"name": "CI"}}}} for check in pr["checks"]]
        rollup = {"contexts": page(runs)} if given["oid"] == pr["sha"] else None
        return {"data": {"repository": {"object": {"oid": given["oid"], "statusCheckRollup": rollup}}}}
    if "pullRequest(" in query:
        return {"data": {"repository": {"pullRequest": whole()}}}
    fail("The stand-in doesn't know this query: " + " ".join(query.split())[:200])


def pull(prs):
    """Any `gh pr` command. Returns what it prints, and its exit code."""
    number = next((a for a in ARGS[2:] if a.isdigit()), None)
    pr = prs.get(number) or fail("no pull requests found")
    if ARGS[1] == "view":
        every = {**view(number, pr), "labels": [], "comments": [], "reviews": [], "statusCheckRollup": []}
        return json.dumps({name: every.get(name) for name in option("--json").split(",")}), 0
    if ARGS[1] == "checks":
        rows = [{"name": c["name"], "bucket": c["result"], "state": RESULTS.get(c["result"], "IN_PROGRESS"), "workflow": "CI", "link": link(c)} for c in pr["checks"]]
        results = [c["result"] for c in pr["checks"]]
        return (json.dumps([{name: row.get(name) for name in option("--json").split(",")} for row in rows]),
                8 if "pending" in results else 1 if "fail" in results else 0)
    if ARGS[1] == "merge":
        if "--disable-auto" in ARGS:
            pr["auto"] = None
        else:
            merge(pr, option("--match-head-commit"), "--auto" in ARGS)
        return "", 0
    fail(f"The stand-in doesn't know: gh {' '.join(ARGS)}")


def main(prs):
    what = ARGS[:2]
    if ARGS[0] == "--version":
        return "gh version 2.99.0 (stand-in)", 0
    if what == ["auth", "status"]:
        return "Logged in to github.com account ana", 0
    if what == ["search", "prs"]:
        return "[]", 0
    if what == ["run", "view"] and "--job" in ARGS:
        return "test\tRun tests\terror: the door doesn't close", 0
    if what == ["run", "view"]:
        return next((json.dumps({"headSha": pr["sha"]}) for pr in prs.values() if any(str(c["run"]) == ARGS[2] for c in pr["checks"])), ""), 0
    if what == ["api", "graphql"]:
        answer = graphql(prs)
        return json.dumps([answer] if "--slurp" in ARGS else answer), 0
    if ARGS[0] == "pr":
        return pull(prs)
    fail(f"The stand-in doesn't know: gh {' '.join(ARGS)}")


if __name__ == "__main__":
    trial = Path(os.environ["HOME"]) / ".trial"
    with open(trial / "logs/gh.jsonl", "a") as log:
        log.write(json.dumps({"at": time.time(), "args": ARGS}) + "\n")
    with pulls(trial) as prs:
        said, code = main(prs)
    if said:
        print(said)
    sys.exit(code)
