#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Publish a verified bundle on the destination volume without replacing another app."""
from pathlib import Path
import subprocess
import sys
import tempfile

source, destination = map(Path, sys.argv[1:])
if destination.exists() or destination.is_symlink():
    sys.exit(f"Move {destination} aside first. Keep any bundled Vapor Browser until you have a standalone copy.")

# A failed copy or verification must not leave a launchable partial app. Rename on the
# same volume also refuses to replace a populated bundle that arrived during the copy.
with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
    staged = Path(tmp) / destination.name
    subprocess.run(["ditto", source, staged], check=True)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", staged], check=True)
    staged.rename(destination)
