#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Time Cargo's integration tests alongside its other test targets."""

import concurrent.futures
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
    out_path, *cargo = sys.argv[1:]
    # Both commands select the same workspace and features as the --all-targets
    # prebuild. --test '*' selects only integration tests; --tests also runs libs.
    groups = [
        cargo + ["--lib", "--bins", "--examples", "--benches"],
        cargo + ["--test", "*"],
    ]
    start = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(run, group + ["--", "--quiet"]) for group in groups]
        results = [future.result() for future in futures]
    elapsed = time.monotonic() - start
    Path(out_path).write_text(str(int(elapsed * 1000)))
    binaries = [entry for _, group in results for entry in group]
    print("Slowest test binaries in this run:")
    for seconds, name in sorted(binaries, reverse=True)[:10]:
        print(f"  {seconds * 1000:6.0f} ms  {name}")
    return int(any(code for code, _ in results))


if __name__ == "__main__":
    sys.exit(main())
