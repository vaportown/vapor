# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Verify the bundled SQLite engine and check helpers against Apple deployment floors."""

import argparse
import re
import subprocess
from pathlib import Path


TRIPLE = "arm64-apple-macos14.0"


def imports(path):
    # Weak references are guarded by their caller. Strong ones must resolve at load time.
    output = subprocess.check_output(["nm", "-arch", "arm64", "-um", path], text=True)
    return set(re.findall(r"^\s*\(undefined\) external _(sqlite3_\w+)\b", output, re.M))


# SQLITE_SOURCE_ID from the 3.54.1 amalgamation in the locked libsqlite3-sys crate.
# Stripped release executables retain it because SQLite exposes sqlite_source_id().
SOURCE_ID = b"2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("host", type=Path)
    parser.add_argument("trail", type=Path)
    parser.add_argument("--field", type=Path)
    args = parser.parse_args()

    for path in (args.runtime, args.host, args.field):
        if path is None:
            continue
        dylibs = subprocess.check_output(["otool", "-L", path], text=True)
        if re.search(r"^\s*\S*/libsqlite3[^/ ]*\.dylib ", dylibs, re.M):
            raise SystemExit(f"{path} links system SQLite")
        if external := imports(path):
            raise SystemExit(f"{path} imports SQLite symbols {sorted(external)}")
        # The compatibility helper can omit SQLite.
        if path != args.host and SOURCE_ID not in path.read_bytes():
            raise SystemExit(f"{path} lacks the locked bundled SQLite source ID")

    symbols = imports(args.trail)
    if not symbols:
        return
    # Apple's sqlite3.h carries API_AVAILABLE for newer functions, including
    # ones declared in the build SDK but absent from the target operating system.
    references = "\n".join(f"    (void)&{name};" for name in sorted(symbols))
    source = f"#include <sqlite3.h>\nvoid check(void) {{\n{references}\n}}\n"
    sysroot = subprocess.check_output(["xcrun", "--sdk", "macosx", "--show-sdk-path"], text=True).strip()
    subprocess.run([
        "xcrun", "--sdk", "macosx", "clang", "-target", TRIPLE, "-isysroot", sysroot,
        "-Werror=unguarded-availability", "-Wno-deprecated-declarations", "-x", "c", "-fsyntax-only", "-",
    ], input=source, text=True, check=True)


if __name__ == "__main__":
    main()
