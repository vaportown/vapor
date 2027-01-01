#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""List the sentences in SPEC.md that no test names.

  python3 scripts/spec.py            list them
  python3 scripts/spec.py --strict   also fail when there are any

A test names a sentence in a comment, `// [queue.answer-once]`, or starts its own name with
it, `queue_answer_once_after_a_lost_reply`.
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LIMIT = 68  # A spec that nobody reads protects nothing.
# Where tests live, and how a comment starts there.
PLACES = {"crates/**/*.rs": "//", "specs/*.tla": r"\*", "proofs/**/*.lean": "--", "scripts/test-*": "#"}
TEST = re.compile(r"#\[(?:tokio::)?test\b[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:async\s+)?fn\s+(\w+)|\bfn\s+(real_pty_\w+)")


def sentences():
    """Every name in SPEC.md with its sentence, and what is wrong with the file."""
    names, wrong = {}, []
    for line in (ROOT / "SPEC.md").read_text().splitlines():
        if not line.startswith("- "):
            continue
        found = re.fullmatch(r"- (.+\.) `\[([a-z]+\.[a-z-]+)\]`", line)
        if not found:
            wrong.append(f"This line needs one sentence and one name: {line}")
        elif found[2] in names:
            wrong.append(f"Two sentences are named {found[2]}.")
        else:
            names[found[2]] = found[1]
    if len(names) > LIMIT:
        wrong.append(f"SPEC.md has {len(names)} sentences. Keep it to {LIMIT}.")
    return names, wrong


def named_by_tests(names):
    """The sentences that tests name, and names that SPEC.md doesn't have."""
    areas = "|".join(sorted({name.split(".")[0] for name in names}))
    proved, unknown = set(), []
    for pattern, mark in PLACES.items():
        comment = re.compile(re.escape(mark) if mark == r"\*" else mark)
        for path in ROOT.glob(pattern):
            text = path.read_text(errors="replace")
            titles = [f"{(m[1] or m[2]).removeprefix('real_pty_')}_" for m in TEST.finditer(text)]
            proved |= {n for n in names if any(t.startswith(f"{re.sub('[.-]', '_', n)}_") for t in titles)}
            for number, line in enumerate(text.splitlines(), 1):
                start = comment.search(line)
                for name in re.findall(rf"\[((?:{areas})\.[a-z-]+)\]", line[start.end():]) if start else ():
                    if name in names:
                        proved.add(name)
                    else:
                        unknown.append(f"{path.relative_to(ROOT)}:{number} names {name}, which SPEC.md doesn't have.")
    for path in ROOT.glob("blood/**/*_tests.blood"):
        for number, line in enumerate(path.read_text().splitlines(), 1):
            if found := re.match(r'^\s*test\s+"\[([a-z]+\.[a-z-]+)\]', line):
                if found[1] in names:
                    proved.add(found[1])
                else:
                    unknown.append(f"{path.relative_to(ROOT)}:{number} names {found[1]}, which SPEC.md doesn't have.")
    return proved, unknown


def main():
    names, wrong = sentences()
    proved, unknown = named_by_tests(names)
    print(f"{len(proved)} of {len(names)} sentences have a test.")
    for name, sentence in names.items():
        if name not in proved:
            print(f"  [{name}] {sentence}")
    print(*(f"FAIL: {line}" for line in wrong), *unknown, sep="\n", end="\n" if wrong or unknown else "")
    strict = "--strict" in sys.argv[1:]
    return 1 if wrong or strict and (unknown or len(proved) < len(names)) else 0


if __name__ == "__main__":
    sys.exit(main())
