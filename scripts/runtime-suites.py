#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run independent packaged CLI fixtures under one concurrency limit."""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import time

MISSION = Path(__file__).with_name("test-mission-lifecycle.py")


def plan(directory, archive):
    root = str(directory)
    vapor = str(directory / "vapor")
    # Each case owns its HOME, database, daemon, and socket. Keep all cases
    # under the original shared deadline, including time waiting for a slot.
    cases = runpy.run_path(str(MISSION))["DEFAULT_CASES"]
    limit = 180 if archive else 240
    missions = [([sys.executable, str(MISSION), root, "--case", case], limit) for case in cases]
    if not archive:
        return missions[:1] + [
            ([sys.executable, "scripts/test-mission-shadow-plan.py", vapor], 180),
            ([sys.executable, "scripts/test-local-file-commands.py", root], 180),
        ] + missions[1:]
    suites = [
        ([sys.executable, "scripts/test-daemon-restart-guard.py", vapor], 120),
        ([sys.executable, "scripts/test-install.py", "scripts/install.sh", str(directory / "vapord"), vapor], 120),
        ([sys.executable, "scripts/test-prompt-history-package.py", root], 50),
        ([sys.executable, "scripts/test-session-approval.py", root, "--paired-input-only"], 35),
        ([sys.executable, "scripts/test-chapter-reader.py", root], 90),
        ([sys.executable, "scripts/test-trail.py", root], 50),
    ]
    if archive == "x86_64-unknown-linux-gnu":
        suites.append(([sys.executable, "scripts/test-host-health-record.py", vapor], 60))
    return missions + suites


def run(entry, start):
    cmd, limit = entry
    began = time.monotonic()
    name = Path(cmd[1]).stem
    if cmd[1] == str(MISSION):
        name += "/" + cmd[-1]
        limit = max(0, limit - (began - start))
    try:
        if not limit:
            raise subprocess.TimeoutExpired(cmd, limit)
        proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                              timeout=limit, env={**os.environ, "PYTHONUNBUFFERED": "1"})
        code, output, expired = proc.returncode, proc.stdout, False
    except subprocess.TimeoutExpired as exc:
        output = exc.stdout.decode(errors="replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        code, expired = 124, True
    return dict(suite=name, queued_ms=round((began-start)*1000), elapsed_ms=round((time.monotonic()-began)*1000),
                exit=code, timed_out=expired), output


def exercise(suites, workers):
    start = time.monotonic()
    failed = []
    with ThreadPoolExecutor(max_workers=workers) as pool:
        pending = {pool.submit(run, entry, start): entry[0] for entry in suites}
        for future in as_completed(pending):
            result, output = future.result()
            print("runtime-suite", json.dumps(result, sort_keys=True), flush=True)
            if output:
                print(output, end="" if output.endswith("\n") else "\n", flush=True)
            if result["exit"]:
                cmd = pending[future]
                reason = "Timed out" if result["timed_out"] else f'Failed with exit {result["exit"]}'
                print(reason, *cmd, file=sys.stderr, flush=True)
                failed.append((result["exit"], cmd))
    if failed:
        raise subprocess.CalledProcessError(*failed[0])


def run_suites(directory, archive=None):
    workers = min(4, os.cpu_count() or 2) if archive else 3
    exercise(plan(directory, archive), workers)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--archive", metavar="TARGET")
    args = parser.parse_args()
    run_suites(args.directory, args.archive)
