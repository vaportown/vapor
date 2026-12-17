#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Read all reported Vapor checks via REST while GitHub GraphQL is unavailable."""
import argparse
import json
import re
import subprocess
import time


def rows(page, key):
    items = page[key]
    if not isinstance(items, list) or len(items) != page["total_count"]:
        raise ValueError(f"Incomplete {key} response")
    return items


def inspect(get, pr, head, run):
    def check_head():
        pull = get(f"pulls/{pr}")
        if pull["number"] != pr or pull["head"]["sha"] != head or pull["state"] != "open":
            raise ValueError("Pull request changed or closed")
        if pull["mergeable"] is False or pull["mergeable_state"] == "dirty":
            raise ValueError("Pull request has conflicts")
        return pull["mergeable"] is True

    ready = check_head()
    ci = get(f"actions/runs/{run}")
    if (ci["id"] != run or ci["name"] != "CI" or ci["path"] != ".github/workflows/ci.yml"
            or ci["event"] != "pull_request" or ci["head_sha"] != head
            or not any(p["number"] == pr for p in ci["pull_requests"])):
        raise ValueError("CI run does not match this pull request and commit")
    checks = rows(get(f"commits/{head}/check-runs?per_page=100"), "check_runs")
    status = get(f"commits/{head}/status?per_page=100")
    contexts = rows(status, "statuses")
    if status["sha"] != head or any(c["head_sha"] != head for c in checks):
        raise ValueError("Unexpected commit in check results")

    waiting = sum(c["status"] != "completed" for c in checks)
    waiting += sum(c["state"] == "pending" for c in contexts)
    failed = [c["name"] for c in checks if c["status"] == "completed"
              and c["conclusion"] not in ("success", "neutral", "skipped")]
    failed += [c["context"] for c in contexts if c["state"] not in ("success", "pending")]
    print(f"{head[:7]}  {len(checks)} checks, {len(contexts)} statuses, {waiting} pending, "
          f"failed {ascii(failed)}", flush=True)
    if waiting or ci["status"] != "completed" or not ready:
        return None
    required = [c for c in checks if c["name"] == "Required"
                and c["check_suite"]["id"] == ci["check_suite_id"]]
    if len(required) != 1 or required[0]["conclusion"] != "success":
        raise ValueError("Missing successful Required check from this CI run")
    if not check_head():
        return None
    return ci["conclusion"] == "success" and not failed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pr", type=int, required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--run", type=int, required=True, help="CI workflow run ID")
    args = parser.parse_args()
    if min(args.pr, args.run) <= 0 or not re.fullmatch("[a-f0-9]{40}", args.head):
        parser.error("Use positive IDs and the full commit SHA")
    deadline = time.monotonic() + 3600

    def get(path):
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError("Watch timed out")
        return json.loads(subprocess.check_output([
            "gh", "api", "--hostname", "github.com", "--method", "GET",
            "repos/vaportown/vapor/" + path,
        ], timeout=min(left, 45)))

    while True:
        result = inspect(get, args.pr, args.head, args.run)
        if result is not None:
            return 0 if result else 1
        time.sleep(max(0, min(120, deadline - time.monotonic())))


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (KeyError, ValueError, TypeError, OSError, subprocess.SubprocessError) as error:
        raise SystemExit(f"Cannot verify all checks. {error!a}") from None
