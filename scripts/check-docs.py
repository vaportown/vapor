#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Check links, commands, and release references in product instructions.

Links count when they point inside this repository, to a file or a heading. Commands count
in code blocks and in `code`, against the root help that the command line's own test pins.
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HELP = ROOT / "crates/vapor/tests/golden/help.txt"
# Synced from another repository, with examples that aren't Vapor's own.
SYNCED = {"STYLE.md", "WRITING.md"}
WORD = r"[a-z][a-z0-9-]*"


def commands(text):
    """Each command in the help, with the words that may follow it. None means any word."""
    known = {}
    for name, rest in re.findall(rf"(?m)^  vapor ({WORD})(.*)$", text):
        # The description starts after two spaces. `<value>` and `[--flag]` aren't subcommands.
        usage = re.sub(r"<[^>]*>|\[--[^\]]*\]|--[\w-]+", " ", rest.split("  ")[0])
        known.setdefault(name, set()).update(re.findall(rf"(?<![\w.-]){WORD}|ARGS", usage))
    return {name: None if not words or "ARGS" in words else words for name, words in known.items()}


def slug(heading):
    heading = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading)
    return re.sub(r"[^\w\- ]", "", heading.strip().lower()).replace(" ", "-")


def anchors(path):
    prose = re.sub(r"(?ms)^```.*?^```", "", path.read_text())
    found = set(re.findall(r'<a (?:id|name)="([^"]+)"', prose))
    for heading in re.findall(r"(?m)^#+ (.+)$", prose):
        name, n = slug(heading), 0
        while (name if not n else f"{name}-{n}") in found:
            n += 1
        found.add(name if not n else f"{name}-{n}")
    return found


def check(path, known):
    text = path.read_text()
    code = re.findall(r"(?ms)^ *```\w*\n(.*?)^ *```", text)
    prose = re.sub(r"(?ms)^ *```.*?^ *```", "", text)
    if path == ROOT / "README.md" or path.is_relative_to(ROOT / "docs") or path.name == "guide.md":
        for match in re.finditer(r"\b(?:Vapor v?\d+\.\d+|coming from Vapor|replacing Vapor|migration steps)\b", prose, re.I):
            yield f"describe what to do without release history: {match.group()}"
    targets = re.findall(r"\]\(([^)\s]+)[^)]*\)", prose) + re.findall(r'(?:href|src|srcset)="([^"]+)"', prose)
    links = [t for t in targets if not re.match(r"[a-z+]+:", t)]
    for link in links:
        name, _, anchor = link.partition("#")
        target = (path.parent / name).resolve() if name else path
        if not target.exists():
            yield f"no such file: {link}"
        elif anchor and target.suffix == ".md" and anchor not in anchors(target):
            yield f"no such heading: {link}"
    lines = [line.strip() for block in code for line in block.splitlines()]
    named = re.findall(rf"(?m)^(?:\$ )?vapor ({WORD})(?: ({WORD})(?![\w./=-]))?", "\n".join(lines))
    named += re.findall(rf"`vapor ({WORD})(?: ({WORD})(?![\w./=-]))?[^`]*`", prose)
    for command, sub in named:
        if command not in known:
            yield f"no such command: vapor {command}"
        elif sub and known[command] and sub not in known[command]:
            yield f"no such command: vapor {command} {sub}"


def main():
    known = commands(HELP.read_text())
    if len(known) < 5:
        sys.exit(f"{HELP} lists too few commands to check anything")
    files = subprocess.check_output(["git", "ls-files", "-z", "*.md"], cwd=ROOT, text=True).split("\0")[:-1]
    problems = [f"{name}: {problem}" for name in files
                if name not in SYNCED and (ROOT / name).exists()
                for problem in dict.fromkeys(check(ROOT / name, known))]
    if problems:
        sys.exit("\n".join(f"FAIL: {problem}" for problem in problems))
    print(f"check-docs OK ({len(files)} documents, {len(known)} commands).")


if __name__ == "__main__":
    main()
