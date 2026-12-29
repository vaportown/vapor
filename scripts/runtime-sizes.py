#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Check the installed binaries against their release target limits."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re

MIB = 1024**2
METRICS = {"runtimeBytes": "imageMiB", "installedBytes": "executablesMiB"}


def unique(pairs):
    result = {}
    for name, value in pairs:
        if name in result:
            raise ValueError(f"duplicate field {name!r}")
        result[name] = value
    return result


def growth(change, targets):
    """A change owns its increase, even when some of it fits under the base limit."""
    fields = {"pr", "baseRun", "run", "baseCommit", "commit", "targets"}
    if not isinstance(change, dict) or change.keys() != fields:
        raise ValueError("expected the pull request, two CI runs, both commits, and targets")
    for name in ("pr", "baseRun", "run"):
        if type(change[name]) is not int or change[name] <= 0:
            raise ValueError(f"expected a positive {name} number")
    for name in ("baseCommit", "commit"):
        if not isinstance(change[name], str) or not re.fullmatch("[0-9a-f]{40}", change[name]):
            raise ValueError(f"invalid {name}")
    if change["baseRun"] == change["run"] or change["baseCommit"] == change["commit"]:
        raise ValueError("compare two distinct builds")
    sizes = change["targets"]
    if not isinstance(sizes, dict) or sizes.keys() != targets.keys():
        raise ValueError("expected measurements for every release target")
    increases = {}
    for target, pair in sizes.items():
        if not isinstance(pair, dict) or pair.keys() != METRICS.keys():
            raise ValueError(f"expected runtime and installed sizes for {target}")
        increases[target] = {}
        for metric in METRICS:
            values = pair[metric]
            if (not isinstance(values, list) or len(values) != 2 or
                    any(type(n) is not int or not 0 < n < 2**53 for n in values)):
                raise ValueError(f"expected two byte counts for {target} {metric}")
            before, after = values
            increases[target][metric] = max(0, after - before)
        if any(total <= image for image, total in zip(pair["runtimeBytes"], pair["installedBytes"])):
            raise ValueError(f"installed sizes must include the plugin host for {target}")
    if not any(any(row.values()) for row in increases.values()):
        raise ValueError("no increase to record")
    return increases


def budgets(root, *, before_pr=None):
    config = json.loads((root / "budgets.json").read_text(), object_pairs_hook=unique)
    directory = root / "budgets/release"
    for path in (directory.parent, directory):
        if path.is_symlink() or (path.exists() and not path.is_dir()):
            raise ValueError(f"expected a directory at {path}")
    if not directory.exists():
        return config
    limits = config["releaseTargets"]
    runs, commits = set(), set()
    for path in sorted(directory.iterdir()):
        if path.is_symlink() or not path.is_file() or not re.fullmatch(r"[1-9][0-9]*\.json", path.name):
            raise ValueError(f"expected a regular <pr>.json file at {path}")
        try:
            change = json.loads(path.read_text(), object_pairs_hook=unique)
            increases = growth(change, limits)
            if path.name != f"{change['pr']}.json":
                raise ValueError("filename must match the pull request number")
            if change["run"] in runs or change["commit"] in commits:
                raise ValueError("already counted this build")
            runs.add(change["run"])
            commits.add(change["commit"])
        except ValueError as error:
            raise ValueError(f"{path}: {error}") from error
        if change["pr"] == before_pr:
            continue  # Rerunning record must show the same starting limits.
        for target, metrics in increases.items():
            for metric, amount in metrics.items():
                # Keep the original headroom once. Rounding each PR would accumulate slack.
                key = METRICS[metric]
                ceiling = int(limits[target][key] * MIB) + amount
                if ceiling >= 2**53:
                    raise ValueError(f"{path} exceeds the range for exact byte counts")
                limits[target][key] = ceiling / MIB
    return config


def report(target, mode, sha, measurements, limits):
    """Log the instant size feedback became available, before any later checks."""
    if mode not in ("standard", "official") or not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("invalid build mode or checkout revision")
    if not re.fullmatch(r"[a-z0-9_-]+", target):
        raise ValueError("invalid size target")
    observed = datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
    metrics = {}
    over = []
    for key, size in measurements.items():
        # The greatest integral number of bytes allowed by the existing MiB ceiling.
        limit = int(limits[key] * MIB)
        delta = size - limit
        metrics[key] = {"bytes": size, "limit_bytes": limit, "delta_bytes": delta}
        if delta > 0:
            over.append(f"{key} {size:,} bytes (+{delta:,} over {limit:,})")
    print("VAPOR_SIZE_V1 " + json.dumps({
        "build": "archive", "target": target, "mode": mode, "sha": sha,
        "observed_at": observed, "size_failure_at": observed if over else None, "metrics": metrics,
    }, separators=(",", ":")), flush=True)
    if over:
        print(f"Over budget at {observed} for {target} ({mode}, {sha}): " + ", ".join(over), flush=True)


def programs(stage):
    cli, daemon, helper = (stage / name for name in ("vapor", "vapord", "vapor-plugin-host"))
    for path in (cli, daemon, helper):
        if not path.is_file() or path.is_symlink():
            raise ValueError(f"expected a regular release file at {path}")
    if not cli.samefile(daemon) or cli.samefile(helper):
        raise ValueError("the two command names must share one inode and the plugin host must be separate")
    # A build for tests opens no password store, so it is never a release. It holds this
    # text of vapor-os's secrets/openrouter.rs.
    for path in (cli, helper):
        if b"A build for tests opens no password store." in path.read_bytes():
            raise ValueError(f"{path.name} is a build for tests")
    return cli, helper


def archive(target, stage):
    cli, helper = programs(stage)
    config = budgets(Path(__file__).resolve().parents[1])
    limits = config["releaseTargets"][target]
    image = cli.stat().st_size
    total = image + helper.stat().st_size
    print(f"{target}: runtime {image:,} bytes, Vapor native executables {total:,} bytes")
    trails = sorted(stage.glob("vapor-trail-*"))
    if len(trails) != 1 or not trails[0].is_file() or trails[0].is_symlink():
        raise ValueError(f"expected one regular Vapor Trail executable in {stage}")
    trail = trails[0].stat().st_size
    print(f"{target}: {trails[0].name} {trail:,} bytes")
    # Only the producing job knows the compiler setting and checked-out
    # commit. Consumers still enforce every limit on the downloaded archive.
    if mode := os.environ.get("VAPOR_SIZE_MODE"):
        report(target, mode, os.environ["VAPOR_BUILD_COMMIT"],
               {"imageMiB": image, "executablesMiB": total, "trailExecutableMiB": trail},
               {**limits, "trailExecutableMiB": config["trailExecutableMiB"]})
    if image > limits["imageMiB"] * MIB or total > limits["executablesMiB"] * MIB:
        raise ValueError(f"release exceeds {limits['imageMiB']} MiB image or "
                         f"{limits['executablesMiB']} MiB native installation limit. "
                         "Compare the change with its base using scripts/release-budget.py record --help.")
    if trail > config["trailExecutableMiB"] * MIB:
        raise ValueError(f"{trails[0].name} exceeds the {config['trailExecutableMiB']} MiB Trail executable limit")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target")
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    archive(args.target, args.stage)
