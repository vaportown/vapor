#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Inspect the OS-owned request before and after clean and abrupt process exit."""

import os
import pathlib
import queue
import signal
import threading
import subprocess
import sys
import time


def observed():
    """The processes that hold Vapor's requests. On Windows, the class of the request."""
    if sys.platform == "win32":
        text = subprocess.check_output(["powercfg", "/requests"], timeout=10).decode(errors="replace")
        # The system request includes this process name. Other active power requests
        # (for example the CI runner and its recording tools) remain untouched.
        section = None
        found = set()
        for line in text.splitlines():
            line = line.strip()
            if line.endswith(":"):
                section = line[:-1].upper()
            if "qualify_keep_awake.exe" in line.lower():
                found.add(section)
        if found and found != {"SYSTEM"}:
            raise AssertionError(f"unexpected Windows request classes: {found}")
        return sorted(found)
    text = subprocess.check_output(
        ["/usr/bin/systemd-inhibit", "--list", "--no-legend", "--no-pager"],
        text=True, timeout=10,
    )
    found = []
    for row in text.splitlines():
        prefix, reason, mode = row.partition("Keep awake while Vapor is open")
        fields = prefix.split()
        if reason and fields and fields[0] == "Vapor":
            if fields[-1] != "idle" or mode.strip() != "block":
                raise AssertionError("unexpected Linux inhibitor class or mode")
            found.append(int(fields[3]))
    return found


def expect(count, besides=()):
    end = time.monotonic() + 5
    while True:
        found = observed()
        if len(found) == count and not set(found) & set(besides):
            return found
        if time.monotonic() >= end:
            raise AssertionError(f"expected {count} OS idle requests, found {found}")
        time.sleep(0.05)


RELEASED, KILLED, AGAIN = "ordinary release", "process-death cleanup", "the time until the next start"


def main():
    binary = pathlib.Path(sys.argv[1]).resolve(strict=True)
    expect(0)
    for ending in (RELEASED, KILLED) if sys.platform == "win32" else (RELEASED, KILLED, AGAIN):
        with subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
            try:
                ready = queue.Queue(maxsize=1)
                def read_ack():
                    ready.put(proc.stdout.readline().strip())
                threading.Thread(target=read_ack, daemon=True).start()
                if ready.get(timeout=10) != "held":
                    raise AssertionError("local OS did not accept the idle request")
                held = expect(1)
                if ending == KILLED:
                    proc.kill()
                else:
                    proc.stdin.write("again\n" if ending == AGAIN else "")
                    proc.stdin.close()
                proc.wait(timeout=5)
                if ending != KILLED and proc.returncode:
                    raise AssertionError(f"normal exit failed with {proc.returncode}")
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=5)
        if ending == AGAIN:
            [left] = expect(1, besides=held)
            os.kill(left, signal.SIGTERM)
        expect(0)
        print("Verified OS idle request and", ending)


if __name__ == "__main__":
    main()
