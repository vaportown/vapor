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


STORE = Path(__file__).resolve().parents[1] / "crates" / "vapor-store"


def run(command, *, cwd=None):
    binaries = []
    current = "vapor-store unit tests" if cwd == STORE else None
    mark = time.monotonic()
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


def run_suites(cargo, targets):
    integrations = {r["target"]["name"] for r in targets if r["target"]["kind"] == ["test"]}
    pty = "e2e_pty_rotation"
    integrations.remove(pty)
    units = cargo + ["--lib", "--bins", "--examples", "--benches"]
    # The integration group finishes several seconds before the unit group.
    # Give it the store library from the same warm build. Building the package
    # separately would select different dependency features. Keep Cargo in
    # charge of the whole package if it gains another non-integration target.
    store = [r for r in targets if r["target"]["kind"] != ["test"]
             and Path(r["manifest_path"]).resolve().parent == STORE]
    split = len(store) == 1 and store[0]["target"]["kind"] == ["lib"] and store[0]["profile"]["test"]
    if split:
        units += ["--exclude", "vapor-store"]

    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        unit_run = pool.submit(run, units + ["--", "--quiet"])
        results = []
        # Start the store before the daemon tests reach their write-heavy phase.
        if split:
            results.append(run([store[0]["executable"], "--quiet"], cwd=STORE))
        if integrations:
            selectors = [arg for name in sorted(integrations) for arg in ("--test", name)]
            results.append(run(cargo + selectors + ["--", "--quiet"]))
        results.append(unit_run.result())
    # The PTY mocks need their own settle windows inside the same timer.
    results.append(run(cargo + ["--test", pty, "--", "--quiet"]))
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
