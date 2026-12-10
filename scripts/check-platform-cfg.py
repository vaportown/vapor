#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Keep platform conditionals inside crates/vapor-os: the count anywhere else may only fall.

A platform conditional is a `cfg(...)`, `cfg!(...)`, or `cfg_attr(...)` under crates/
whose parenthesised body, however many lines it spans, names `unix`, `windows`,
`target_os`, `target_family`, `target_env`, or `target_vendor`, or names a cfg alias a
build script of the same crate sets with `rustc-cfg=`. Each `rustc-cfg` a build script
prints counts too, and so does each `CARGO_CFG_` variable naming the platform that it
reads. A body ends at its balancing parenthesis or, when a parenthesis inside a string
leaves it open, at the first `;`, brace, or bracket, so one stray `cfg(` cannot hide the
conditionals after it. Also counted: each `[target.<triple>]` table in a TOML file, each
read of `TARGET` (`env!("TARGET")`, `var("TARGET")`, `var_os("TARGET")`), and, in any
`.cargo/config` or `.cargo/config.toml` in the repository, each `--cfg` flag. Files in
crates/vapor-os and in a crate's own `tests/` folder (its integration tests) are not
counted. scripts/platform-ledger.json holds the count for every other file that has one.

Known limits, so the count is a ratchet against drift and not a proof:
- a predicate a macro builds from its arguments, `#[cfg($p)]` inside `macro_rules!` with
  the platform named at the call site, is counted only where the call site itself writes
  a `cfg(` body;
- exclusion goes by where a file sits, so `#[path = "..."]` can compile a file from a
  `tests/` folder or from crates/vapor-os into another crate's library uncounted.
- a target written as a dotted key (`target.<triple>.dependencies.x = ...`) rather than
  a `[target.<triple>]` table header is not counted;
- a read of `TARGET` through a variable holding the name (`var(name)`), and any read of
  `HOST`, are not counted.

The check fails when a file's count rises, when a file the ledger does not name gains one,
and when the ledger is higher than the code (so the ledger always says where things
stand): run with --update to lower it. --update never raises a count; with no ledger yet,
it writes one with the counts as they are. With --base REF (CI passes the pull request's
base commit), it also fails when the ledger names a file the base's ledger does not or
gives a file a higher count than the base's, so a count raised by hand does not pass.
Usage: check-platform-cfg.py [--update] [--base REF] [REPOSITORY]
"""
from pathlib import Path
import json
import re
import subprocess
import sys

PLATFORM = r"unix|windows|target_os|target_family|target_env|target_vendor"
OPEN = re.compile(r"\bcfg(?:_attr)?\s*(?:!\s*)?\(")
ALIAS = re.compile(r"rustc-cfg=([A-Za-z_][A-Za-z0-9_]*)")
SETS_CFG = re.compile(r"rustc-cfg")
READS_CFG = re.compile(r"\bCARGO_CFG_(?:UNIX|WINDOWS|TARGET_(?:OS|FAMILY|ENV|VENDOR))\b")
TRIPLE_TABLE = re.compile(r"^\s*\[\s*target\.\s*[\"']?[A-Za-z0-9_.]+-[A-Za-z0-9_.-]+", re.M)
READS_TARGET = re.compile(r"\b(?:env!|var(?:_os)?)\s*\(\s*\"TARGET\"")
CFG_FLAG = re.compile(r"--cfg\b")
CARGO_CONFIG = re.compile(r"(?:^|/)\.cargo/config(?:\.toml)?$")
# A cfg predicate never holds these; reaching one means the body was never closed.
OUTSIDE = set(";{}[]")
LEDGER = "scripts/platform-ledger.json"
DESCRIPTION = (
    "Platform conditionals per file outside crates/vapor-os and tests/ folders. "
    "scripts/check-platform-cfg.py fails when a count rises or a new file appears; "
    "move platform code into vapor-os instead, then lower the count with --update."
)


def counted(name):
    parts = name.split("/")
    if CARGO_CONFIG.search(name):
        return True
    return parts[0] == "crates" and parts[1:2] != ["vapor-os"] and parts[2:3] != ["tests"]


def bodies(text):
    """Each cfg's parenthesised body, across lines; a cfg inside a closed one is skipped."""
    end = 0
    for match in OPEN.finditer(text):
        if match.start() < end:
            continue
        depth, i = 0, match.end() - 1
        while i < len(text) and text[i] not in OUTSIDE:
            if text[i] == "(":
                depth += 1
            elif text[i] == ")":
                depth -= 1
                if depth == 0:
                    break
            i += 1
        # Only a closed body hides the cfgs inside it.
        if i < len(text) and text[i] == ")":
            end = i + 1
        yield text[match.end() : i]


def conditionals(name, text, aliases):
    words = PLATFORM + "".join("|" + re.escape(a) for a in sorted(aliases))
    platform = re.compile(rf"\b(?:{words})\b")
    found = sum(1 for body in bodies(text) if platform.search(body))
    found += len(SETS_CFG.findall(text)) + len(READS_CFG.findall(text)) + len(READS_TARGET.findall(text))
    if name.endswith(".toml") or CARGO_CONFIG.search(name):
        found += len(TRIPLE_TABLE.findall(text))
    if CARGO_CONFIG.search(name):
        found += len(CFG_FLAG.findall(text))
    return found


def counts(root):
    names = subprocess.check_output(
        ["git", "-C", str(root), "ls-files", "-z", "--", "crates", ".cargo", "**/.cargo"]
    ).decode()
    texts = {}
    for name in filter(None, names.split("\0")):
        try:
            texts[name] = (root / name).read_text(encoding="utf-8")
        except (UnicodeDecodeError, FileNotFoundError, IsADirectoryError):
            continue
    aliases = {}
    for name, text in texts.items():
        aliases.setdefault(name.split("/")[1], set()).update(ALIAS.findall(text))
    found = {}
    for name, text in texts.items():
        if counted(name):
            n = conditionals(name, text, aliases.get(name.split("/")[1], set()))
            if n:
                found[name] = n
    return found


def base_ledger(root, ref):
    """The ledger at `ref`, or None when that commit has none yet; a missing commit fails."""
    known = subprocess.run(["git", "-C", str(root), "cat-file", "-e", f"{ref}^{{commit}}"], capture_output=True)
    if known.returncode != 0:
        raise SystemExit(f"FAIL: base commit {ref} is not in this checkout; fetch it first")
    shown = subprocess.run(["git", "-C", str(root), "show", f"{ref}:{LEDGER}"], capture_output=True, text=True)
    return json.loads(shown.stdout)["files"] if shown.returncode == 0 else None


def main(argv):
    update = "--update" in argv
    args = [a for a in argv if a != "--update"]
    base = None
    if "--base" in args:
        i = args.index("--base")
        base = args[i + 1]
        del args[i : i + 2]
    root = Path(args[0] if args else Path(__file__).resolve().parent.parent)
    path = root / LEDGER
    ledger = json.loads(path.read_text())["files"] if path.exists() else {}
    failures = []
    if base is not None:
        before = base_ledger(root, base)
        if before is None:
            print(f"{base} has no {LEDGER}; nothing to compare with")
        else:
            failures += [
                f"{name}: the ledger says {n}, above the base's {before.get(name, 0)}; counts may only fall"
                for name, n in sorted(ledger.items())
                if n > before.get(name, 0)
            ]
    now = counts(root)
    rose = [
        f"{name}: {n} platform conditionals, the ledger allows {ledger.get(name, 0)}; "
        "put platform code in crates/vapor-os"
        for name, n in sorted(now.items())
        if n > ledger.get(name, 0)
    ]
    # The first --update, with no ledger yet, records the counts as they are.
    if update and not path.exists():
        rose = []
    failures += rose
    fell = [
        f"{name}: the ledger says {n}, the code has {now.get(name, 0)}"
        for name, n in sorted(ledger.items())
        if now.get(name, 0) < n
    ]
    for line in failures:
        print("FAIL:", line, file=sys.stderr)
    if failures:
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
