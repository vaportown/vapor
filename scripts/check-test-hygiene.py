#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Fail if test socket servers await listener.accept() without a timeout."""

from __future__ import annotations

import re
import sys
from pathlib import Path

ACCEPT_AWAIT_RE = re.compile(r"\b(?:listener|tcp|unix|socket)\s*\.\s*accept\s*\(\s*\)\s*\.\s*await\b")
SAFE_LINE_RE = re.compile(r"\b(?:while\s+let|timeout\s*\(|select!\s*\{)")


def find_unbounded_accepts(source: str, rel_path: str) -> list[str]:
    errors: list[str] = []
    lines = source.splitlines()
    for idx, line in enumerate(lines, start=1):
        stripped = line.strip()
        if stripped.startswith("//"):
            continue
        if not ACCEPT_AWAIT_RE.search(line):
            continue
        window_start = max(0, idx - 3)
        window = "\n".join(
            raw.split("//", 1)[0] for raw in lines[window_start:idx]
        )
        if SAFE_LINE_RE.search(window):
            continue
        errors.append(
            f"{rel_path}:{idx}: unbounded socket accept().await can hang test runs forever; "
            "wrap listener.accept() in tokio::time::timeout(...) or a select! branch"
        )
    return errors


def check_repo(root: Path) -> list[str]:
    crates_dir = root / "crates"
    errors: list[str] = []
    for path in sorted(crates_dir.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8")
        errors.extend(find_unbounded_accepts(text, rel))
    return errors


def main(argv: list[str]) -> int:
    root = Path(argv[1]).resolve() if len(argv) > 1 else Path(__file__).resolve().parents[1]
    errors = check_repo(root)
    if errors:
        for err in errors:
            print(f"FAIL: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
