#!/usr/bin/env python3
"""Keep platform conditionals inside crates/vapor-os: the count anywhere else may only fall.

A platform conditional is a line under crates/ with `cfg(`, `cfg!(`, or `cfg_attr(` that
names `unix`, `windows`, `target_os`, `target_family`, or `target_env`. Lines in
crates/vapor-os and in any `tests/` folder are not counted. scripts/platform-ledger.json
holds the count for every other file that has one. The check fails when a file's count rises, when
a file the ledger does not name gains one, and when the ledger is higher than the code (so
the ledger always says where things stand): run with --update to lower it. --update never
raises a count; with no ledger yet, it writes one with the counts as they are.
Usage: check-platform-cfg.py [--update] [REPOSITORY]
"""
from pathlib import Path
import json
import re
import subprocess
import sys

CONDITIONAL = re.compile(r"\bcfg(?:_attr)?!?\(.*\b(?:unix|windows|target_os|target_family|target_env)\b")
LEDGER = "scripts/platform-ledger.json"
DESCRIPTION = (
    "Platform conditionals per file outside crates/vapor-os and tests/ folders. "
    "scripts/check-platform-cfg.py fails when a count rises or a new file appears; "
    "move platform code into vapor-os instead, then lower the count with --update."
)


def counted(name):
    parts = name.split("/")
    return parts[0] == "crates" and parts[1:2] != ["vapor-os"] and "tests" not in parts[:-1]


def counts(root):
    names = subprocess.check_output(["git", "-C", str(root), "ls-files", "-z", "--", "crates"]).decode()
    found = {}
    for name in filter(None, names.split("\0")):
        if not counted(name):
            continue
        try:
            text = (root / name).read_text(encoding="utf-8")
        except (UnicodeDecodeError, FileNotFoundError):
            continue
        n = sum(1 for line in text.splitlines() if CONDITIONAL.search(line))
        if n:
            found[name] = n
    return found


def main(argv):
    update = "--update" in argv
    args = [a for a in argv if a != "--update"]
    root = Path(args[0] if args else Path(__file__).resolve().parent.parent)
    path = root / LEDGER
    ledger = json.loads(path.read_text())["files"] if path.exists() else {}
    now = counts(root)
    rose = [
        f"{name}: {n} platform conditionals, the ledger allows {ledger.get(name, 0)}; "
        "put platform code in crates/vapor-os"
        for name, n in sorted(now.items())
        if n > ledger.get(name, 0)
    ]
    fell = [
        f"{name}: the ledger says {n}, the code has {now.get(name, 0)}"
        for name, n in sorted(ledger.items())
        if now.get(name, 0) < n
    ]
    # The first --update, with no ledger yet, records the counts as they are.
    if update and not path.exists():
        rose = []
    for line in rose:
        print("FAIL:", line, file=sys.stderr)
    if rose:
        return 1
    if update:
        body = {"description": DESCRIPTION, "files": dict(sorted(now.items()))}
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(body, indent=2) + "\n")
        print(f"{LEDGER}: {sum(now.values())} platform conditionals in {len(now)} files")
        return 0
    for line in fell:
        print("FAIL:", line, "(lower it: scripts/check-platform-cfg.py --update)", file=sys.stderr)
    if fell:
        return 1
    print(f"platform conditionals outside vapor-os: {sum(now.values())} in {len(now)} files, as the ledger says")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
