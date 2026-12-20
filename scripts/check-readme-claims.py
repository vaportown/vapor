#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Give README edits a separate Cumulus scan without changing the checkout."""

from fnmatch import fnmatchcase
import json
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SUITE = "scripts/fixtures/readme-mutations.json"


def read(root, name):
    path = root / name
    if root not in path.parents or path.resolve() != path or not path.is_file():
        raise ValueError(f"Expected a regular file inside the checkout: {name}")
    return path.read_bytes()


def decode(data):
    def unique(pairs):
        result = dict(pairs)
        if len(result) != len(pairs):
            raise ValueError("Duplicate key in claim cases")
        return result
    return json.loads(data, object_pairs_hook=unique)


def load_cases(root):
    shared = decode(read(root, "cumulus.tests.json"))["cases"]
    journey = decode(read(root, "scripts/fixtures/terminal-journey-mutations.json"))
    raw = read(root, SUITE)
    suite = decode(raw)
    cases = suite["cases"]
    # The first separate run took 118 document cases from the shared suite.
    if (suite["version"] != 1 or len(cases) < 118 or not cases.keys().isdisjoint(shared)
            or not cases.keys().isdisjoint(journey)):
        raise ValueError("README cases must be present and distinct from the other suites")
    if any(c["path"] == "README.md" and c.get("kind") == "document" for c in shared.values()):
        raise ValueError(f"Put README document edits in {SUITE}")
    for name, case in cases.items():
        if case["path"] != "README.md" or case["kind"] != "document":
            raise ValueError(f"{name} needs a README document edit")
    if len({(c["before"], c["after"]) for c in cases.values()}) != len(cases):
        raise ValueError("Repeated README edit")
    return raw, cases


def verify(cases, rows):
    if len(rows) != len(cases) or {row["id"] for row in rows} != cases.keys():
        raise ValueError("Incomplete Cumulus results for README edits")
    for row in rows:
        expected = sorted(cases[row["id"]]["expect"])
        if (row["path"] != "README.md" or row["kind"] != "document"
                or row["passed"] is not True or row["affected"] != expected):
            raise ValueError(f"Unexpected README result: {row}")


def main():
    raw, cases = load_cases(ROOT)
    registry = read(ROOT, "cumulus.json")
    patterns = decode(registry)["documents"]
    # Read the same tracked names and current working bytes as Cumulus. Copy
    # every registered document because marker order can cross file boundaries.
    env = dict(PATH=os.environ["PATH"], TMPDIR=tempfile.gettempdir(),
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_ATTR_NOSYSTEM="1")
    tracked = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT, env=env, timeout=20)
    with tempfile.TemporaryDirectory(prefix="vapor-readme-") as folder:
        stage = Path(folder)
        for name in tracked.decode().split("\0"):
            if name and any(fnmatchcase(name, p) for p in patterns):
                data = read(ROOT, name)
                (stage / name).parent.mkdir(parents=True, exist_ok=True)
                (stage / name).write_bytes(data)
        (stage / "cumulus.json").write_bytes(registry)
        (stage / "cumulus.tests.json").write_bytes(raw)
        # Only names are needed in the disposable index. No hooks, filters or commits.
        subprocess.run(["git", "init", "--quiet", "--template="], cwd=stage, env=env, timeout=20, check=True)
        subprocess.run(["git", "add", "-Nf", "--", "."], cwd=stage, env=env, timeout=20, check=True)
        result = subprocess.run(["cumulus", "test", "--json"], cwd=stage, env=env, timeout=90,
                                stdout=subprocess.PIPE)
        if result.stdout:
            verify(cases, decode(result.stdout))
        result.check_returncode()
        if not result.stdout:
            raise ValueError("Cumulus returned no README results")
    print(f"{len(cases)} README claim edits passed")


if __name__ == "__main__":
    main()
