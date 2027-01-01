#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Reuse Cargo's input times for identical Git entries in a pull request."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

marker = Path("target/.saved-from")
saved = Path("target/.source-times.json")


def tracked():
    # A tree ID changes on edits, mode changes, additions, and deletions below it.
    subprocess.run(["git", "diff", "--quiet", "--no-ext-diff", "HEAD", "--"], check=True)
    raw = subprocess.check_output(["git", "ls-tree", "-rtz", "HEAD"])
    entries = {}
    for record in raw.split(b"\0"):
        if record:
            identity, name = record.split(b"\t", 1)
            if b" commit " not in identity:
                entries[os.fsdecode(name)] = identity.decode("ascii")
    return entries


def recorded(commit, now):
    try:
        data = json.loads(saved.read_bytes())
        if data["commit"] == commit and isinstance(data["entries"], dict):
            entries = data["entries"]
            if all(isinstance(v, list) and len(v) == 2 and isinstance(v[0], str)
                   and type(v[1]) is int and 0 < v[1] <= now for v in entries.values()):
                return entries
    except (FileNotFoundError, KeyError, TypeError, ValueError):
        pass
    # Older builds have only .saved-from. Keep dependencies, but recheck local inputs.
    return {}


def restore(commit, entries):
    now = time.time_ns()
    previous = recorded(commit, now)
    # A checkout filter can change file contents without changing the stored blob.
    for name in previous.keys() | entries.keys():
        if Path(name).name == ".gitattributes" and entries.get(name) != previous.get(name, (None,))[0]:
            previous = {}
            break
    # Cargo's default build script fingerprint uses the newest file in a package.
    # Removing an older file can leave that time unchanged.
    removed = previous.keys() - entries.keys()
    rebuild = {str(parent / "build.rs") for name in removed for parent in Path(name).parents}
    changed = 0
    for name, identity in entries.items():
        original, stamp = previous.get(name, (None, now))
        if original != identity or name in rebuild:
            stamp = now
            changed += 1
        # Only paths from the current checkout reach the filesystem.
        os.utime(name, ns=(stamp, stamp), follow_symlinks=False)
    print(f"Started from {commit}. Reused {len(entries) - changed} of {len(entries)} input times.")


if __name__ == "__main__":
    if any(path.is_symlink() for path in (saved.parent, saved, marker)):
        sys.exit("Use a build directory and metadata files without symbolic links.")
    entries = tracked()
    if sys.argv[1:] == ["save"]:
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        marker.write_text(commit + "\n")
        times = {name: (identity, os.lstat(name).st_mtime_ns) for name, identity in entries.items()}
        saved.write_text(json.dumps({"commit": commit, "entries": times}))
    elif sys.argv[1:] in (["can-restore"], ["restore"]):
        # Cargo sees the target's time through a symlink. Even a new link can
        # point to a file older than the build, including outside the checkout.
        if any(identity.startswith("120000 ") for identity in entries.values()):
            sys.exit("The checkout contains a symbolic link.")
        if sys.argv[1] == "restore":
            restore(marker.read_text().strip(), entries)
    else:
        sys.exit("Choose save, can-restore, or restore.")
