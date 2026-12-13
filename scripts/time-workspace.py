#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Time Cargo's integration tests alongside its other test targets."""

import concurrent.futures
import json
import re
import subprocess
import sys
import time
from pathlib import Path


CRATES = Path(__file__).resolve().parents[1] / "crates"
STORE = CRATES / "vapor-store"
QUEUED = (CRATES / "vapor-core", CRATES / "vapor-providers")
PTY = "e2e_pty_rotation"


def run(command, *, cwd=None, label=None):
    binaries = []
    current = label
    mark = time.monotonic()
    if label:
        print(f"     Running {label} ({command[0]})", flush=True)
    with subprocess.Popen(
        command, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
    ) as process:
        for raw in process.stdout:
            now = time.monotonic()
            line = raw.decode("utf-8", "replace")
            # Cargo's Running line names a binary, even when CI enables color.
            plain = re.sub(r"\x1b\[[0-9;]*m", "", line)
            if re.match(r"\s+Running ", plain):
                if current is not None:
                    binaries.append((now - mark, current))
                current, mark = plain.strip()[len("Running "):], now
            sys.stdout.buffer.write(raw)
            sys.stdout.buffer.flush()
        code = process.wait()
    if current is not None:
        binaries.append((time.monotonic() - mark, current))
    return code, binaries


def warm_binary(candidates, kind):
    if len(candidates) != 1:
        return None
    record = candidates[0]
    if record["target"]["kind"] != [kind] or not record["profile"]["test"]:
        return None
    return record.get("executable")


def run_suites(cargo, targets):
    tests = [r for r in targets if r["target"]["kind"] == ["test"]]
    integrations = {r["target"]["name"] for r in tests} - {PTY}
    pty = [r for r in tests if r["target"]["name"] == PTY]
    units = cargo + ["--lib", "--bins", "--examples", "--benches"]
    # Use the warm workspace binaries. Building each package separately
    # would change the dependency features and add compilation to the timer.
    libraries = {}
    for crate in (STORE, *QUEUED):
        # Excluding a package here also excludes its binaries, examples, and
        # benches. Leave the package with Cargo if any appear.
        candidates = [
            r for r in targets if r["target"]["kind"] != ["test"]
            and Path(r["manifest_path"]).resolve().parent == crate
        ]
        if executable := warm_binary(candidates, "lib"):
            libraries[crate] = executable
            units += ["--exclude", crate.name]

    def run_library(crate):
        return run([libraries[crate], "--quiet"], cwd=crate, label=f"{crate.name} unit tests")

    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        jobs = [pool.submit(run, units + ["--", "--quiet"])]
        results = []
        # Start the store before the daemon tests reach their write-heavy phase.
        if STORE in libraries:
            results.append(run_library(STORE))
        if integrations:
            selectors = [arg for name in sorted(integrations) for arg in ("--test", name)]
            jobs.append(pool.submit(run, cargo + selectors + ["--", "--quiet"]))
        # Whichever Cargo group finishes first can pick up the next library.
        jobs.extend(pool.submit(run_library, crate) for crate in QUEUED if crate in libraries)
        results.extend(job.result() for job in jobs)
    # Run the PTY mocks alone, inside the timer. This test reads its Cargo
    # paths at compile time. Keep Cargo in charge of any other target.
    binary = warm_binary(pty, "test")
    directory = CRATES / "vapor"
    if binary and Path(pty[0]["manifest_path"]).resolve().parent == directory:
        results.append(run([binary, "--quiet"], cwd=directory, label=f"tests/{PTY}.rs"))
    else:
        results.append(run(cargo + ["--test", PTY, "--", "--quiet"]))
    return results


def main():
    out_path, targets_path, *cargo = sys.argv[1:]
    cargo.append("--no-fail-fast")
    with open(targets_path) as reports:
        targets = [
            record for line in reports
            if (record := json.loads(line))["reason"] == "compiler-artifact"
            and record.get("executable")
        ]
    start = time.monotonic()
    results = run_suites(cargo, targets)
    elapsed = time.monotonic() - start
    Path(out_path).write_text(str(int(elapsed * 1000)))
    binaries = [entry for _, group in results for entry in group]
    print("Slowest test binaries in this run:")
    for seconds, name in sorted(binaries, reverse=True)[:10]:
        print(f"  {seconds * 1000:6.0f} ms  {name}")
    return int(any(code for code, _ in results))


if __name__ == "__main__":
    sys.exit(main())
