#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Does build output that isn't on the disk yet slow the workload of check-static-perf.sh?

Each round builds the workload again and times it twice in a row, as the script does. In every
second round `sync` comes between the build and the first run.
"""
import json
import re
import subprocess
import sys
import time

TARGET = "x86_64-unknown-linux-musl"
CRATES = ["vapor-sim", "vapor-store", "vapor-core", "vapor-proto", "vapor-events", "vapor-vt"]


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


def unwritten():
    text = open("/proc/meminfo").read()
    return [int(re.search(rf"^{name}:\s+(\d+)", text, re.M).group(1)) // 1024 for name in ("Dirty", "Writeback")]


def run(binary, label):
    dirty, writeback = unwritten()
    start = time.monotonic()
    marks = {}
    with subprocess.Popen([binary, "--nocapture"], stdout=subprocess.PIPE, text=True) as p:
        for line in p.stdout:
            m = re.search(r"PERF_METRIC (\w+)=([\d.]+)", line)
            if m:
                marks[m.group(1)] = (time.monotonic() - start, m.group(2))
    wall = time.monotonic() - start
    assert p.returncode == 0
    disk = marks["event_append_us_p95"][0] - marks["approval_fast_allow_ms_p95"][0]
    print(f"{label:32} {wall * 1000:7.0f} ms, of that {disk * 1000:7.0f} ms writing; p95 {marks['event_append_us_p95'][1]:>8} us,"
          f" p99 {marks['event_append_us_p99'][1]:>8} us; before it {dirty:5} MB unwritten, {writeback:4} MB on their way", flush=True)


subprocess.run("lscpu | grep 'Model name'; df -h . /tmp; cat /proc/sys/vm/dirty_expire_centisecs", shell=True, check=True)
binary = build()
for attempt in (1, 2):
    run(binary, f"first build, attempt {attempt}")
order = [False, True] if sys.argv[1] == "1" else [True, False]
for number in range(1, 4):
    for flushed in order:
        subprocess.run(["cargo", "clean", "--release", "--target", TARGET] + [a for c in CRATES for a in ("-p", c)],
                       check=True, stderr=subprocess.DEVNULL)
        started = time.monotonic()
        binary = build()
        took = time.monotonic() - started
        if flushed:
            t = time.monotonic()
            subprocess.run(["sync"], check=True)
            print(f"built in {took:.0f} s, sync took {time.monotonic() - t:.1f} s", flush=True)
        else:
            print(f"built in {took:.0f} s", flush=True)
        for attempt in (1, 2):
            run(binary, f"{number} {'after sync' if flushed else 'as the script'}, attempt {attempt}")
