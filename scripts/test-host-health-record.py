#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Exercise the finite foreground recorder with a disposable home and a real local CLI."""
import json
import os
from pathlib import Path
import queue
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time


def check_linux_reading(sample, home):
    memory = Path("/proc/meminfo").read_text().splitlines()
    total_kib = next(int(line.split()[1]) for line in memory if line.startswith("MemTotal:"))
    assert sample["memory_total_bytes"] == total_kib * 1024
    assert 0 < sample["memory_available_bytes"] <= sample["memory_total_bytes"]
    assert 0 <= sample["cpu_busy_basis_points"] <= 10_000
    for key, path in (("root_filesystem", "/"), ("vapor_data_filesystem", home)):
        disk = os.statvfs(path)
        assert sample[key]["total_bytes"] == disk.f_blocks * disk.f_frsize
    assert sample["vapor_data_filesystem"]["location"] == "existing_ancestor"
    route = sample["network"]
    if route is not None:
        assert route["interface_index"] in dict(socket.if_nameindex())
    print(f"Linux reading: CPU {sample['cpu_busy_basis_points']} basis points, "
          f"RAM {sample['memory_total_bytes']} B, data volume {sample['vapor_data_filesystem']['total_bytes']} B, "
          f"default interface {route['interface_index'] if route else 'unavailable'}.")


def exercise(binary, home, suspend):
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "SystemDrive", "WINDIR", "TEMP", "TMP") if k in os.environ}
    env.update(HOME=str(home), USERPROFILE=str(home))
    before = set(home.rglob("*"))
    count = 7 if suspend else 3
    args = [str(binary), "host", "health", "record", "--count", str(count)]
    proc = subprocess.Popen(args, cwd=home, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    lines = queue.Queue()

    def receive():
        for line in proc.stdout:
            lines.put(line)
        lines.put(None)

    reader = threading.Thread(target=receive, daemon=True)
    reader.start()
    rows = []
    try:
        while True:
            line = lines.get(timeout=12)
            if line is None:
                break
            assert len(line) < 8192 and str(home).encode() not in line
            rows.append(json.loads(line))
            if suspend and len(rows) == 1:
                proc.send_signal(signal.SIGSTOP)
                time.sleep(3.1)
                proc.send_signal(signal.SIGCONT)
        assert proc.wait(timeout=5) == 0, proc.stderr.read()
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=5)
        reader.join(timeout=2)
        proc.stdout.close()
        proc.stderr.close()
    next_slot, previous = 0, None
    missed = []
    for row in rows:
        assert row["slot"] == next_slot and row["every_ms"] == 1000 and row["version"] == 1
        if row["kind"] == "gap":
            assert row["slots"] > 0 and row["observed_at_unix_ms"] is not None
            missed.append((row["reason"], row["slots"]))
            next_slot += row["slots"]
            previous = None
            continue
        assert row["kind"] == "sample"
        sample = row["sample"]
        if sys.platform == "linux" and row["slot"] == 0:
            check_linux_reading(sample, home)
        begin, end = row["started_at_unix_ms"], sample["observed_at_unix_ms"]
        assert 0 < begin <= end and 200 <= sample["interval_ms"] <= 2000
        assert previous is None or previous < end
        assert (row["between_windows"] is None) == (previous is None)
        assert (row["rate_issues"]["cpu"] is None) == (sample["cpu_busy_basis_points"] is not None)
        assert (row["rate_issues"]["network"] is None) == (sample["network"] is not None)
        previous = end
        next_slot += 1
    assert next_slot == count and rows[-1]["kind"] == "sample"
    if suspend:
        assert any(reason == "missed_schedule" and n >= 2 for reason, n in missed), missed
    else:
        assert not missed, missed
    assert set(home.rglob("*")) == before, "recording created additional state"
    print(f"Verified {next_slot} foreground slots, {len(rows)} streamed rows, gaps {missed}.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="vapor-health-record-") as tmp:
        binary = Path(sys.argv[1]).resolve(strict=True)
        exercise(binary, Path(tmp), False)
        if os.name == "posix":
            subprocess.run([sys.executable, str(Path(__file__).with_name("test-passive-host-health.py")), str(binary), "record", "--count", "1"], check=True, timeout=20)
            exercise(binary, Path(tmp), True)
