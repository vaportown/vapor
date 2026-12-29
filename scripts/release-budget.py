#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Show effective package limits or record a pull request's measured increase."""
import argparse
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sizes = runpy.run_path(str(ROOT / "scripts/runtime-sizes.py"))


def github(path):
    return subprocess.check_output(
        ["gh", "api", f"repos/vaportown/vapor/{path}"], timeout=60,
    ).decode(errors="replace")


def latest_run(sha, event, fetch):
    runs = json.loads(fetch(
        f"actions/workflows/ci.yml/runs?head_sha={sha}&event={event}&per_page=1"
    ))["workflow_runs"]
    return runs[0]["id"] if runs else None


def reference(parent, fetch):
    # A main push skips packaging. Reuse a manual build or the source PR's build.
    run = latest_run(parent, "workflow_dispatch", fetch)
    if not run:
        for pull in json.loads(fetch(f"commits/{parent}/pulls")):
            if pull["merged_at"] and pull["merge_commit_sha"] == parent:
                run = latest_run(pull["head"]["sha"], "pull_request", fetch)
                break
    if not run:
        raise ValueError(f"no package run found for {parent}. Supply --base-run for that tree.")
    return run


def read_build(run, targets, fetch):
    """Read the standard build even if the size check itself failed."""
    info = json.loads(fetch(f"actions/runs/{run}"))
    if info["path"] != ".github/workflows/ci.yml" or info["id"] != run:
        raise ValueError(f"expected a Vapor CI run for {run}")
    jobs = json.loads(fetch(f"actions/runs/{run}/jobs?per_page=100"))
    if jobs["total_count"] != len(jobs["jobs"]):
        raise ValueError(f"missing jobs in run {run}")
    measurements = {}
    commits = set()
    for target in targets:
        name = f"release / Build ({target})"
        matches = [job for job in jobs["jobs"] if job["name"] == name]
        if len(matches) != 1 or matches[0]["status"] != "completed":
            raise ValueError(f"expected one completed {name} job in run {run}")
        job = matches[0]
        if job["head_sha"] != info["head_sha"] or job["run_id"] != run:
            raise ValueError(f"mixed revisions in run {run}")
        logs = fetch(f"actions/jobs/{job['id']}/logs")
        records = []
        for line in logs.splitlines():
            if match := re.fullmatch(r"\S+ VAPOR_SIZE_V1 (.+)", line):
                record = json.loads(match[1], object_pairs_hook=sizes["unique"])
                if record["mode"] == "standard":
                    records.append(record)
        if len(records) != 1 or records[0]["target"] != target or records[0]["build"] != "archive":
            raise ValueError(f"expected one standard archive measurement for {target} in run {run}")
        record = records[0]
        commits.add(record["sha"])
        measurements[target] = {key: record["metrics"][field]["bytes"]
                                for key, field in sizes["METRICS"].items()}
    if len(commits) != 1:
        raise ValueError(f"mixed revisions in run {run}")
    sha = commits.pop()
    if not isinstance(sha, str) or not re.fullmatch("[0-9a-f]{40}", sha):
        raise ValueError(f"invalid build commit in run {run}")
    build = json.loads(fetch(f"git/commits/{sha}"))
    parents = [p["sha"] for p in build["parents"]]
    head = info["head_sha"]
    if build["sha"] != sha or (sha != head and (len(parents) != 2 or parents[1] != head)):
        raise ValueError(f"measurement does not match the checkout in run {run}")
    return build, measurements


def compare(pr, base_run, run, targets, fetch=github, *, checkout=None):
    if any(n is not None and n < 1 for n in (pr, base_run, run)):
        raise ValueError("pull request and run numbers must be positive")
    pull = json.loads(fetch(f"pulls/{pr}"))
    head = pull["head"]["sha"]
    if checkout is not None and (checkout != head or pull["state"] != "open"):
        raise ValueError(f"switch to the pushed head of open pull request #{pr}")
    run = run or latest_run(head, "pull_request", fetch)
    if not run:
        raise ValueError(f"no CI run found for #{pr} at {head}")
    build, after = read_build(run, targets, fetch)
    parents = build["parents"]
    if len(parents) != 2 or parents[1]["sha"] != head:
        raise ValueError(f"run {run} must test the current head of #{pr}")
    # A squash changes the commit ID. The built source must match the first parent.
    parent = json.loads(fetch(f"git/commits/{parents[0]['sha']}"))
    base_run = base_run or reference(parents[0]["sha"], fetch)
    base, before = read_build(base_run, targets, fetch)
    if parent["tree"]["sha"] != base["tree"]["sha"]:
        raise ValueError(f"run {base_run} did not build the base tree of run {run}")
    return {
        "pr": pr, "baseRun": base_run, "run": run,
        "baseCommit": base["sha"], "commit": build["sha"],
        "targets": {t: {k: [before[t][k], after[t][k]] for k in sizes["METRICS"]} for t in targets},
    }


def save(root, change):
    """Publish one complete file. Concurrent writers cannot replace each other's evidence."""
    directory = root / "budgets/release"
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"{change['pr']}.json"
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        source = Path(tmp) / path.name
        source.write_text(json.dumps(change, indent=2) + "\n")
        try:
            os.link(source, path)
        except FileExistsError:
            if path.is_symlink() or not path.is_file() or path.read_bytes() != source.read_bytes():
                raise ValueError(f"{path} already exists. Review it before replacing it.") from None
    return path


def check_pr(pr, root=ROOT):
    """A feature cannot count both its own file and a shared increase."""
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root, text=True)

    paths = git("diff", "--no-renames", "--name-status", "HEAD^1", "HEAD", "--",
                "budgets/release").splitlines()
    # A release or revert can retire measurements. Other PRs keep them intact.
    if all(path.startswith("D\t") for path in paths):
        return
    if paths != [f"A\tbudgets/release/{pr}.json"]:
        raise ValueError(f"add only budgets/release/{pr}.json or retire previous measurements separately")
    before = json.loads(git("show", "HEAD^1:budgets.json"))
    after = json.loads(git("show", "HEAD:budgets.json"))
    if before["releaseTargets"] != after["releaseTargets"]:
        raise ValueError("restore releaseTargets before adding a measured increase")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("show", help="print the combined limits in MiB without contacting GitHub")
    check = commands.add_parser("check", help="check the CI merge against its first parent")
    check.add_argument("pr", type=int)
    record = commands.add_parser("record", help="compare two CI runs and write budgets/release/PR.json")
    record.add_argument("pr", type=int, help="pull request number")
    record.add_argument("--base-run", type=int, help="CI run that built the base tree")
    record.add_argument("--run", type=int, help="CI run on the pull request")
    record.add_argument("--dry-run", action="store_true", help="print the measurements without writing")
    args = parser.parse_args()
    before_pr = args.pr if args.command == "record" else None
    limits = sizes["budgets"](ROOT, before_pr=before_pr)["releaseTargets"]
    if args.command == "show":
        print(json.dumps(limits, indent=2))
        return
    if args.command == "check":
        check_pr(args.pr)
        return
    checkout = None if args.dry_run else subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    change = compare(args.pr, args.base_run, args.run, limits, checkout=checkout)
    increases = sizes["growth"](change, limits)
    if args.dry_run:
        print(json.dumps(change, indent=2))
    else:
        print(save(ROOT, change).relative_to(ROOT))
    print(f"Package limits in bytes for runs {change['baseRun']} and {change['run']}", file=sys.stderr)
    for target, delta in increases.items():
        runtime = int(limits[target]["imageMiB"] * sizes["MIB"])
        installed = int(limits[target]["executablesMiB"] * sizes["MIB"])
        print(f"- {target} runtime {runtime:,} to {runtime + delta['runtimeBytes']:,}, "
              f"installed {installed:,} to {installed + delta['installedBytes']:,}", file=sys.stderr)


if __name__ == "__main__":
    try:
        main()
    except (KeyError, ValueError, OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Cannot read release budgets. {error}")
