#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Inspect the OS-owned request before and after clean and abrupt process exit."""

import pathlib
import queue
import threading
import subprocess
import sys
import time


def observed():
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
        return bool(found)
    text = subprocess.check_output(
        ["/usr/bin/systemd-inhibit", "--list", "--no-legend", "--no-pager"],
        text=True, timeout=10,
    )
    found = False
    for row in text.splitlines():
        prefix, reason, mode = row.partition("Keep awake while Vapor is open")
        fields = prefix.split()
        if reason and fields and fields[0] == "Vapor":
            if fields[-1] != "idle" or mode.strip() != "block":
                raise AssertionError("unexpected Linux inhibitor class or mode")
            found = True
    return found


def expect(wanted):
    end = time.monotonic() + 5
    while observed() != wanted:
        if time.monotonic() >= end:
            raise AssertionError(f"OS idle request did not reach {wanted}")
        time.sleep(0.05)


def main():
    binary = pathlib.Path(sys.argv[1]).resolve(strict=True)
    expect(False)
    for abrupt in (False, True):
        with subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
            try:
                ready = queue.Queue(maxsize=1)
                def read_ack():
                    ready.put(proc.stdout.readline().strip())
                threading.Thread(target=read_ack, daemon=True).start()
                if ready.get(timeout=10) != "held":
                    raise AssertionError("local OS did not accept the idle request")
                expect(True)
                if abrupt:
                    proc.kill()
                else:
                    proc.stdin.close()
                proc.wait(timeout=5)
                if not abrupt and proc.returncode:
                    raise AssertionError(f"normal exit failed with {proc.returncode}")
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=5)
        expect(False)
        print("Verified OS idle request and", "process-death cleanup" if abrupt else "ordinary release")


if __name__ == "__main__":
    main()
