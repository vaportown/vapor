# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check the symbol versions required by each shipped x86-64 GNU executable."""
import os
from pathlib import Path
import re
import subprocess
import sys


def check(path):
    result = subprocess.check_output(
        ["readelf", "--version-info", "--wide", str(path)],
        text=True, env={**os.environ, "LC_ALL": "C"}, timeout=15,
    )
    _, section, needs = result.partition("Version needs section")
    if not section:
        raise ValueError(f"{path.name}: missing ELF version requirements")
    library = None
    versions = {}
    for line in needs.splitlines():
        if match := re.search(r"\bFile: (\S+)", line):
            library = match[1]
        elif match := re.search(r"\bName: GLIBC_(\S+)", line):
            release = match[1]
            if not library or not re.fullmatch(r"\d+(?:\.\d+)+", release):
                raise ValueError(f"{path.name}: unexpected glibc requirement {release!r}")
            versions.setdefault(library, set()).add(tuple(map(int, release.split("."))))
    if "libc.so.6" not in versions:
        raise ValueError(f"{path.name}: no versioned libc.so.6 requirement")
    supported = True
    for library, required in sorted(versions.items()):
        newest = max(required)
        print(f"{path.name}: {library} requires GLIBC_{'.'.join(map(str, newest))}")
        if newest > (2, 39):
            supported = False
    return supported


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit("Pass the extracted Vapor runtime and its native helper")
    results = [check(Path(name)) for name in sys.argv[1:]]
    if not all(results):
        sys.exit("The GNU archive exceeds the Ubuntu 24.04 glibc 2.39 baseline")
