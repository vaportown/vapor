#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check the installed binaries against their release target limits."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re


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
        limit = int(limits[key] * 1024**2)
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
    # A release never carries the test builds' in-memory secret store: its run-time
    # flag exists only in builds with vapor-os's test-store feature.
    # A direct include of a packed store script adds a second copy to a release.
    # Scan both executables, including scripts installed on demand.
    store = Path(__file__).resolve().parents[1] / "crates/vapor-store/src"
    scripts = {
        script.relative_to(store).as_posix(): script.read_bytes()
        for script in sorted(store.rglob("*.sql"))
        if script.parent != store / "sealed"  # Separate sealed-sync feature
    }
    for path in (cli, helper):
        data = path.read_bytes()
        if b"VAPOR_TEST_SECRET_STORE" in data:
            raise ValueError(f"{path.name} was built with the test secret store")
        for name, sql in scripts.items():
            if sql in data:
                raise ValueError(f"{path.name} embeds a second copy of {name}")
    return cli, helper


def archive(target, stage):
    cli, helper = programs(stage)
    config = json.loads((Path(__file__).resolve().parents[1] / "budgets.json").read_text())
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
    if image > limits["imageMiB"] * 1024**2 or total > limits["executablesMiB"] * 1024**2:
        raise ValueError(f"release exceeds {limits['imageMiB']} MiB image or {limits['executablesMiB']} MiB native installation limit")
    if trail > config["trailExecutableMiB"] * 1024**2:
        raise ValueError(f"{trails[0].name} exceeds the {config['trailExecutableMiB']} MiB Trail executable limit")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target")
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    archive(args.target, args.stage)
