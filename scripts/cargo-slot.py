#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Claim an unlocked fixed-path CARGO_TARGET_DIR slot for multi-worktree builds.

Cargo hashes the absolute CARGO_TARGET_DIR (OUT_DIR) into build-script and
downstream crate fingerprints, while a single shared target directory serializes
concurrent agents on .cargo-lock. Holding an exclusive flock on the first free
slot directory under ~/.cache/vapor-target-pool/slot-{0..N-1} gives each active
build an isolated lock at a stable path that any later worktree reuses.

On macOS, unbundled test binaries inside huge debug/deps directories trigger
O(N) directory scans in syspolicyd at exec time. Slots exceeding the entry
threshold automatically prune stale hashed artifacts while holding the slot lock.
"""

from __future__ import annotations

import argparse
import fcntl
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

DEFAULT_PRUNE_HOURS = 24.0
DEFAULT_DEPS_THRESHOLD = 8000


def default_pool_dir() -> Path:
    override = os.environ.get("VAPOR_TARGET_POOL_DIR")
    if override:
        return Path(override).expanduser()
    xdg = os.environ.get("XDG_CACHE_HOME")
    base = Path(xdg).expanduser() if xdg else (Path.home() / ".cache")
    return base / "vapor-target-pool"


def try_lock_slot(pool: Path, index: int) -> int | None:
    lock_path = pool / f"slot-{index}.lock"
    fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        os.close(fd)
        return None
    return fd


def _dir_exceeds_entries(path: Path, limit: int) -> bool:
    if limit <= 0:
        return path.is_dir()
    if not path.is_dir():
        return False
    count = 0
    try:
        with os.scandir(path) as it:
            for _ in it:
                count += 1
                if count > limit:
                    return True
    except OSError:
        return False
    return False


def _newest_mtime(path: Path, max_depth: int = 2) -> float:
    newest = path.lstat().st_mtime
    for root, dirs, files in os.walk(path):
        rel = Path(root).relative_to(path)
        if len(rel.parts) > max_depth:
            dirs[:] = []
            continue
        for name in files[:64]:
            try:
                mt = os.lstat(os.path.join(root, name)).st_mtime
                if mt > newest:
                    newest = mt
            except OSError:
                pass
        if len(rel.parts) == max_depth:
            dirs[:] = []
    return newest


def prune_stale_artifacts(
    slot_dir: Path,
    max_age_hours: float = DEFAULT_PRUNE_HOURS,
    entry_threshold: int = DEFAULT_DEPS_THRESHOLD,
    now: float | None = None,
) -> int:
    if max_age_hours <= 0:
        return 0
    cutoff = (time.time() if now is None else now) - (max_age_hours * 3600.0)
    removed = 0
    for profile in ("debug", "release"):
        prof_dir = slot_dir / profile
        deps_dir = prof_dir / "deps"
        if not _dir_exceeds_entries(deps_dir, entry_threshold):
            continue
        try:
            with os.scandir(deps_dir) as it:
                for entry in it:
                    try:
                        st = entry.stat(follow_symlinks=False)
                        if st.st_mtime >= cutoff:
                            continue
                        if entry.is_dir(follow_symlinks=False):
                            shutil.rmtree(entry.path, ignore_errors=True)
                        else:
                            os.unlink(entry.path)
                        removed += 1
                    except OSError:
                        pass
        except OSError:
            pass

        for sub in ("incremental", ".fingerprint", "build"):
            sub_dir = prof_dir / sub
            if not sub_dir.is_dir():
                continue
            try:
                with os.scandir(sub_dir) as it:
                    for entry in it:
                        try:
                            if entry.is_dir(follow_symlinks=False):
                                if _newest_mtime(Path(entry.path)) < cutoff:
                                    shutil.rmtree(entry.path, ignore_errors=True)
                                    removed += 1
                            elif entry.stat(follow_symlinks=False).st_mtime < cutoff:
                                os.unlink(entry.path)
                                removed += 1
                        except OSError:
                            pass
            except OSError:
                pass
    return removed


def seed_from_warm_slot(
    pool: Path,
    slot_dir: Path,
    max_slots: int,
    prune_hours: float | None = None,
    deps_threshold: int = DEFAULT_DEPS_THRESHOLD,
) -> None:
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
            if prune_hours is None:
                prune_stale_artifacts(
                    donor,
                    max_age_hours=DEFAULT_PRUNE_HOURS,
                    entry_threshold=deps_threshold,
                )
            elif prune_hours > 0:
                prune_stale_artifacts(
                    donor,
                    max_age_hours=prune_hours,
                    entry_threshold=0,
                )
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
        "--prune-hours",
        type=float,
        default=None,
        help="Prune artifacts older than this many hours (0 disables automatic pruning).",
    )
    parser.add_argument(
        "--deps-threshold",
        type=int,
        default=int(
            os.environ.get("VAPOR_TARGET_POOL_DEPS_THRESHOLD", str(DEFAULT_DEPS_THRESHOLD))
        ),
        help=f"Prune automatically when profile/deps exceeds this count (default: {DEFAULT_DEPS_THRESHOLD}).",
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
                seed_from_warm_slot(
                    pool,
                    slot_dir,
                    args.slots,
                    prune_hours=args.prune_hours,
                    deps_threshold=args.deps_threshold,
                )
            break
    if fd is None or slot_dir is None:
        lock_path = pool / "slot-0.lock"
        fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
        fcntl.flock(fd, fcntl.LOCK_EX)
        slot_dir = pool / "slot-0"
        slot_dir.mkdir(parents=True, exist_ok=True)

    try:
        if args.prune_hours is None:
            prune_stale_artifacts(
                slot_dir,
                max_age_hours=DEFAULT_PRUNE_HOURS,
                entry_threshold=args.deps_threshold,
            )
        elif args.prune_hours > 0:
            prune_stale_artifacts(
                slot_dir,
                max_age_hours=args.prune_hours,
                entry_threshold=0,
            )
        env = {**os.environ, "CARGO_TARGET_DIR": str(slot_dir)}
        completed = subprocess.run(cmd, env=env)
        return completed.returncode
    finally:
        os.close(fd)


if __name__ == "__main__":
    raise SystemExit(main())
