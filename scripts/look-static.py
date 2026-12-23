#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""How much of the workload of check-static-perf.sh is the runner's disk, and how much is code?

Runs the same program in turn with its files on the disk and in memory, and prints the wall
time, the time of the processor, and what one small synced write costs on this disk.
"""
import json
import os
import re
import resource
import subprocess
import sys
import tempfile
import time

TARGET = "x86_64-unknown-linux-musl"


def build():
    out = subprocess.run(
        ["cargo", "test", "--release", "--locked", "--target", TARGET, "-p", "vapor-sim",
         "--test", "perf_budgets", "--no-run", "--message-format=json"],
        check=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout
    for line in out.splitlines():
        if line.startswith("{"):
            m = json.loads(line)
            if m.get("reason") == "compiler-artifact" and m.get("executable") and m["target"]["name"] == "perf_budgets":
                return m["executable"]
    sys.exit("no workload was built")


def synced_write_us(folder, count=1000):
    with tempfile.NamedTemporaryFile(dir=folder) as f:
        start = time.monotonic()
        for _ in range(count):
            f.write(b"x" * 4096)
            f.flush()
            os.fsync(f.fileno())
        return (time.monotonic() - start) / count * 1e6


def run(binary, folder, label):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.monotonic()
    marks = {}
    with subprocess.Popen([binary, "--nocapture"], stdout=subprocess.PIPE, text=True,
                          env={**os.environ, "TMPDIR": folder}) as p:
        for line in p.stdout:
            m = re.search(r"PERF_METRIC (\w+)=([\d.]+)", line)
            if m:
                marks[m.group(1)] = (time.monotonic() - start, m.group(2))
    wall = time.monotonic() - start
    assert p.returncode == 0
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    user, system = after.ru_utime - before.ru_utime, after.ru_stime - before.ru_stime
    writing = marks["event_append_us_p95"][0] - marks["approval_fast_allow_ms_p95"][0]
    print(f"{label:12} {wall * 1000:6.0f} ms, of that {writing * 1000:6.0f} ms writing; processor {(user + system) * 1000:6.0f} ms"
          f" ({user * 1000:5.0f} user, {system * 1000:5.0f} system); p95 {marks['event_append_us_p95'][1]:>7} us,"
          f" p99 {marks['event_append_us_p99'][1]:>8} us; one synced write {synced_write_us(folder):6.0f} us", flush=True)


subprocess.run("lscpu | grep 'Model name'; df -h /tmp /dev/shm", shell=True, check=True)
binary = build()
for number in range(1, 8):
    run(binary, "/tmp", f"{number} disk")
    run(binary, "/dev/shm", f"{number} memory")
