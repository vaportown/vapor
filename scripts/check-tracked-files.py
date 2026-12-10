#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Fail when the repository tracks compiled Python or a path inside someone's home folder.

Compiled Python (`__pycache__/`, `*.pyc`, `*.pyo`) is opaque, goes stale on every edit, and
can embed the path of the checkout that made it. A home-folder path (`/Users/<name>/` or
`/home/<name>/`) in a tracked text file names a real machine unless the name is one of the
placeholder names below, which tests and documentation use for examples. Shrunk inputs
that proptest records under `proptest-regressions/` are generated text and are skipped,
and so is this check's own test, whose fixtures must hold paths it catches.
Usage: check-tracked-files.py [REPOSITORY]
"""
from pathlib import Path
import re
import subprocess
import sys

PLACEHOLDER_NAMES = {"alice", "bob", "dev", "example", "me", "owner", "src", "tester", "two", "u", "user", "you"}
SELF_TEST = "scripts/test-check-tracked-files.py"
HOME_PATH = re.compile(rb"/(?:Users|home)/([A-Za-z0-9._-]+)/")

root = Path(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent)
names = subprocess.check_output(["git", "-C", str(root), "ls-files", "-z"]).decode().split("\0")
failures = []
for name in filter(None, names):
    parts = name.split("/")
    if "__pycache__" in parts or name.endswith((".pyc", ".pyo")):
        failures.append(f"{name}: compiled Python must not be tracked")
        continue
    if "proptest-regressions" in parts or name == SELF_TEST:
        continue
    path = root / name
    if not path.is_file() or path.is_symlink():
        continue
    data = path.read_bytes()
    if b"\0" in data[:8192]:
        continue
    for number, line in enumerate(data.splitlines(), 1):
        for match in HOME_PATH.finditer(line):
            if match.group(1).decode() not in PLACEHOLDER_NAMES:
                failures.append(f"{name}:{number}: home-folder path {match.group(0).decode()} "
                                "(use a placeholder such as /Users/dev/)")
for failure in failures:
    print(f"FAIL: {failure}", file=sys.stderr)
sys.exit(1 if failures else 0)
