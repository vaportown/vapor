#!/usr/bin/env python3
"""Cargo runner: runs pty-stress.py on the binary cargo hands it, at each cap in $PTY_CAPS."""
import os, subprocess, sys
here = os.path.dirname(os.path.abspath(__file__))
print(f"binary {sys.argv[1]} cwd {os.getcwd()}", flush=True)
for per in os.environ["PTY_CAPS"].split():
    subprocess.run([sys.executable, os.path.join(here, "pty-stress.py"), sys.argv[1],
                    str(int(per) * os.cpu_count()), os.environ.get("PTY_RUNS", "60")])
