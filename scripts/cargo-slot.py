#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Claim an unlocked fixed-path CARGO_TARGET_DIR slot for multi-worktree builds.

Cargo hashes the absolute CARGO_TARGET_DIR (OUT_DIR) into build-script and
downstream crate fingerprints, while a single shared target directory serializes
concurrent agents on .cargo-lock. Holding an exclusive flock on the first free
slot directory under ~/.cache/vapor-target-pool/slot-{0..N-1} gives each active
build an isolated lock at a stable path that any later worktree reuses.
"""

from __future__ import annotations

import argparse
import fcntl
import os
from pathlib import Path
import shutil
import subprocess
import sys


def default_pool_dir() -> Path:
    override = os.environ.get("VAPOR_TARGET_POOL_DIR")
    if override:
        return Path(override).expanduser()
    xdg = os.environ.get("XDG_CACHE_HOME")
    base = Path(xdg).expanduser() if xdg else (Path.home() / ".cache")
    return base / "vapor-target-pool"


def try_lock_slot(pool: Path, index: int):
    lock_path = pool / f"slot-{index}.lock"
    fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        os.close(fd)
        return None
    return fd


def seed_from_warm_slot(pool: Path, slot_dir: Path, max_slots: int) -> None:
    if (slot_dir / "debug" / "deps").exists() or sys.platform != "darwin":
        return
    for idx in range(max_slots):
        donor = pool / f"slot-{idx}"
        if donor == slot_dir or not (donor / "debug" / "deps").is_dir():
            continue
        # Only seed from an idle donor so half-written artifacts are never cloned.
        donor_fd = try_lock_slot(pool, idx)
        if donor_fd is None:
            continue
        try:
            for sub in ("deps", "build", ".fingerprint"):
                src = donor / "debug" / sub
                dst = slot_dir / "debug" / sub
                if src.exists() and not dst.exists():
                    dst.parent.mkdir(parents=True, exist_ok=True)
                    subprocess.run(
                        ["cp", "-c", "-R", str(src), str(dst)],
                        check=False,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )
            return
        finally:
            os.close(donor_fd)


def acquire_slot(pool: Path, max_slots: int) -> tuple[int, Path]:
    pool.mkdir(parents=True, exist_ok=True)
    for idx in range(max_slots):
        fd = try_lock_slot(pool, idx)
        if fd is not None:
            slot_dir = pool / f"slot-{idx}"
            slot_dir.mkdir(parents=True, exist_ok=True)
            seed_from_warm_slot(pool, slot_dir, max_slots)
            return fd, slot_dir
    # Every slot is busy; wait in FIFO order on slot-0 rather than creating
    # unbounded multi-gigabyte directories.
    lock_path = pool / "slot-0.lock"
    fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX)
    slot_dir = pool / "slot-0"
    slot_dir.mkdir(parents=True, exist_ok=True)
    return fd, slot_dir


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Run a Cargo command with a pooled fixed-path CARGO_TARGET_DIR."
    )
    parser.add_argument(
        "--pool-dir",
        type=Path,
        default=None,
        help="Pool directory (defaults to $VAPOR_TARGET_POOL_DIR or ~/.cache/vapor-target-pool).",
    )
    parser.add_argument(
        "--slots",
        type=int,
        default=int(os.environ.get("VAPOR_TARGET_POOL_SLOTS", "4")),
        help="Maximum concurrent target slots before waiting (default: 4).",
    )
    parser.add_argument(
        "--no-seed",
        action="store_true",
        help="Skip APFS clonefile seeding of a cold slot from an idle warm slot.",
    )
    parser.add_argument(
        "command",
        nargs=argparse.REMAINDER,
        help="Command to execute (for example: cargo test --workspace).",
    )
    args = parser.parse_args(argv)
    if args.slots < 1:
        parser.error("--slots must be >= 1")
    cmd = list(args.command)
    if cmd and cmd[0] == "--":
        cmd = cmd[1:]
    if not cmd:
        parser.error("expected a command to run (for example: cargo check --workspace)")
    if shutil.which(cmd[0]) is None and not Path(cmd[0]).exists():
        print(f"cargo-slot: command not found: {cmd[0]}", file=sys.stderr)
        return 127

    pool = (args.pool_dir.expanduser() if args.pool_dir else default_pool_dir()).resolve()
    pool.mkdir(parents=True, exist_ok=True)
    fd = None
    slot_dir = None
    for idx in range(args.slots):
        fd = try_lock_slot(pool, idx)
        if fd is not None:
            slot_dir = pool / f"slot-{idx}"
            slot_dir.mkdir(parents=True, exist_ok=True)
            if not args.no_seed:
                seed_from_warm_slot(pool, slot_dir, args.slots)
            break
    if fd is None or slot_dir is None:
        lock_path = pool / "slot-0.lock"
        fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
        fcntl.flock(fd, fcntl.LOCK_EX)
        slot_dir = pool / "slot-0"
        slot_dir.mkdir(parents=True, exist_ok=True)

    try:
        env = {**os.environ, "CARGO_TARGET_DIR": str(slot_dir)}
        completed = subprocess.run(cmd, env=env)
        return completed.returncode
    finally:
        os.close(fd)


if __name__ == "__main__":
    raise SystemExit(main())
