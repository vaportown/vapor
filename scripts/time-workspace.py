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


def run(command):
    binaries = []
    current = None
    mark = time.monotonic()
    with subprocess.Popen(
        command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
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


def main():
    out_path, targets_path, *cargo = sys.argv[1:]
    cargo.append("--no-fail-fast")
    # The warm build lists the integration targets that this workspace selection
    # actually compiled, including any added in a new crate.
    with open(targets_path) as reports:
        integrations = {
            record["target"]["name"]
            for line in reports
            if (record := json.loads(line))["reason"] == "compiler-artifact"
            and record.get("executable")
            and record["target"]["kind"] == ["test"]
        }
    # The PTY mocks have real settle windows. Run their binary alone, after both
    # other groups finish, inside the same timed window.
    pty = "e2e_pty_rotation"
    integrations.remove(pty)
    groups = [cargo + ["--lib", "--bins", "--examples", "--benches"]]
    if integrations:
        selectors = [arg for name in sorted(integrations) for arg in ("--test", name)]
        groups.append(cargo + selectors)
    start = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(run, group + ["--", "--quiet"]) for group in groups]
        results = [future.result() for future in futures]
    results.append(run(cargo + ["--test", pty, "--", "--quiet"]))
    elapsed = time.monotonic() - start
    Path(out_path).write_text(str(int(elapsed * 1000)))
    binaries = [entry for _, group in results for entry in group]
    print("Slowest test binaries in this run:")
    for seconds, name in sorted(binaries, reverse=True)[:10]:
        print(f"  {seconds * 1000:6.0f} ms  {name}")
    return int(any(code for code, _ in results))


if __name__ == "__main__":
    sys.exit(main())
