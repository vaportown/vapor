#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Measure installed bytes and allocate the net release link savings to the two roles."""
import argparse
import filecmp
import json
from pathlib import Path


def programs(stage):
    cli, daemon, helper = (stage / name for name in ("vapor", "vapord", "vapor-plugin-host"))
    for path in (cli, daemon, helper):
        if not path.is_file() or path.is_symlink():
            raise ValueError(f"expected a regular release file at {path}")
    if not cli.samefile(daemon) or cli.samefile(helper):
        raise ValueError("the two command names must share one inode and the plugin host must be separate")
    # A release never carries the test builds' in-memory secret store: its run-time
    # flag exists only in builds with vapor-os's test-store feature.
    for path in (cli, helper):
        if b"VAPOR_TEST_SECRET_STORE" in path.read_bytes():
            raise ValueError(f"{path.name} was built with the test secret store")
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
    if image > limits["imageMiB"] * 1024**2 or total > limits["executablesMiB"] * 1024**2:
        raise ValueError(f"release exceeds {limits['imageMiB']} MiB image or {limits['executablesMiB']} MiB native installation limit")
    trails = sorted(stage.glob("vapor-trail-*"))
    if len(trails) != 1 or not trails[0].is_file() or trails[0].is_symlink():
        raise ValueError(f"expected one regular Vapor Trail executable in {stage}")
    trail = trails[0].stat().st_size
    print(f"{target}: {trails[0].name} {trail:,} bytes")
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
    for metric, size in {
        "vapor_bin_mb": shell - saved // 2,
        "vapord_bin_mb": host - saved // 2,
        "runtime_image_mb": image,
        "installed_executables_mb": image + helper.stat().st_size,
    }.items():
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
