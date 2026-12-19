#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Measure installed bytes and allocate the net release link savings to the two roles."""
import argparse
from datetime import datetime, timezone
import filecmp
import json
import os
from pathlib import Path
import re


def report(build, target, mode, sha, measurements, limits):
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
        "build": build, "target": target, "mode": mode, "sha": sha,
        "observed_at": observed, "size_failure_at": observed if over else None, "metrics": metrics,
    }, separators=(",", ":")), flush=True)
    if over:
        print(f"Over budget at {observed} for {target} ({build}, {mode}, {sha}): " + ", ".join(over), flush=True)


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
    limits = {
        "imageMiB": config["budgets"]["runtime_image_mb"]["max"],
        "executablesMiB": config["budgets"]["installed_executables_mb"]["max"],
        **config["releaseTargets"][target],
    }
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
        report("archive", target, mode, os.environ["VAPOR_BUILD_COMMIT"],
               {"imageMiB": image, "executablesMiB": total, "trailExecutableMiB": trail},
               {**limits, "trailExecutableMiB": config["trailExecutableMiB"]})
    if image > limits["imageMiB"] * 1024**2 or total > limits["executablesMiB"] * 1024**2:
        raise ValueError(f"release exceeds {limits['imageMiB']} MiB image or {limits['executablesMiB']} MiB native installation limit")
    if trail > config["trailExecutableMiB"] * 1024**2:
        raise ValueError(f"{trails[0].name} exceeds the {config['trailExecutableMiB']} MiB Trail executable limit")


def measure(build, stage):
    cli, helper = programs(stage)
    image = cli.stat().st_size
    shell = (build / "vapor").stat().st_size
    host = (build / "vapord").stat().st_size
    for artifact, output in ((cli, "vapor-runtime"), (helper, "vapor-plugin-host")):
        if not filecmp.cmp(artifact, build / output, shallow=False):
            raise ValueError(f"staged {artifact.name} differs from the build")
    # These same-toolchain standalone builds measure each role in isolation.
    # Split only net link savings. Both roles conservatively round up an odd byte.
    saved = shell + host - image
    if not 0 <= saved <= min(shell, host):
        raise ValueError("standalone and release image sizes give inconsistent link savings")
    print(f"Release image {image} bytes, separate CLI {shell}, separate daemon {host}, net savings {saved}.")
    sizes = {
        "vapor_bin_mb": shell - saved // 2,
        "vapord_bin_mb": host - saved // 2,
        "runtime_image_mb": image,
        "installed_executables_mb": image + helper.stat().st_size,
    }
    if target := os.environ.get("VAPOR_SIZE_TARGET"):
        config = json.loads((Path(__file__).resolve().parents[1] / "budgets.json").read_text())
        mode = "official" if os.environ.get("VAPOR_OFFICIAL_BUILD") == "1" else "standard"
        report("workspace", target, mode, os.environ["GITHUB_SHA"], sizes,
               {key: config["budgets"][key]["max"] for key in sizes})
    for metric, size in sizes.items():
        print(f"PERF_METRIC {metric}={size / (1024 * 1024):.9f}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", action="store_true", help="check a platform's extracted release")
    parser.add_argument("source", help="target triple for an archive, otherwise the standalone build directory")
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    if args.archive:
        archive(args.source, args.stage)
    else:
        measure(Path(args.source), args.stage)
