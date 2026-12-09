#!/usr/bin/env python3
"""Run the PTY test binary N times at a given number of threads; count failures and
record each test's slowest time."""
import re, subprocess, sys, time
binary, threads, runs = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
fail, walls, slowest = 0, [], {}
for _ in range(runs):
    start = time.monotonic()
    done = subprocess.run([binary, "--test-threads", str(threads), "--report-time"], capture_output=True, text=True)
    walls.append(time.monotonic() - start)
    if done.returncode != 0:
        fail += 1
        out = (done.stdout + done.stderr).splitlines()
        at = next((i for i, l in enumerate(out) if "panicked" in l), 0)
        print("\n".join(l for l in out if "FAILED" in l))
        for l in out[at:at + 50]:
            print("  |", ascii(l)[1:-1][:400])
    for name, t in re.findall(r"^test unix_e2e::(\S+) \.\.\. \w+ <([0-9.]+)s>", done.stdout, re.M):
        slowest[name] = max(slowest.get(name, 0), float(t))
walls.sort()
print(f"PTY {threads} threads: {fail} of {runs} runs failed; wall median {walls[len(walls)//2]*1000:.0f} ms, max {walls[-1]*1000:.0f} ms")
for name, t in sorted(slowest.items(), key=lambda kv: -kv[1])[:6]:
    print(f"  SLOWEST {t*1000:6.0f} ms  {name}")
