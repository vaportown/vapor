# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Verify the bundled SQLite engine and check helpers against Apple deployment floors."""

import argparse
import re
import subprocess
from pathlib import Path


TARGETS = {
    "aarch64-apple-darwin": ("macosx", "arm64-apple-macos14.0"),
    "x86_64-apple-darwin": ("macosx", "x86_64-apple-macos14.0"),
    "aarch64-apple-ios": ("iphoneos", "arm64-apple-ios17.0"),
    "aarch64-apple-ios-sim": ("iphonesimulator", "arm64-apple-ios17.0-simulator"),
    "x86_64-apple-ios": ("iphonesimulator", "x86_64-apple-ios17.0-simulator"),
}


# SQLITE_SOURCE_ID from the 3.54.1 amalgamation in the locked libsqlite3-sys crate.
# Stripped release executables retain it because SQLite exposes sqlite_source_id().
SOURCE_ID = b"2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("bundled", type=Path, nargs="+", help="runtime, plugin host or a thin SDK archive")
    parser.add_argument("--system-helper", type=Path, action="append", default=[])
    parser.add_argument("--nm", default="nm", help="use the compiler's llvm-nm for Rust archives")
    args = parser.parse_args()
    sdk, triple = TARGETS[args.target]
    arch = triple.split("-", 1)[0]
    def nm(path, flags):
        result = subprocess.run([args.nm, "-arch", arch, flags, path], capture_output=True, text=True)
        if result.returncode:
            raise SystemExit(result.stderr or f"could not inspect {path}")
        return result.stdout

    def imports(path):
        # Weak references are guarded by their caller. A strong reference must
        # resolve when dyld loads the binary, regardless of its deployment target.
        return set(re.findall(r"^\s*\(undefined\) external _(sqlite3_\w+)\b", nm(path, "-um"), re.M))

    for path in args.bundled:
        external = imports(path)
        if path.suffix == ".a":
            # Each Rust archive member can reference SQLite defined by another member.
            defined = {name[1:] for name in nm(path, "-gUj").splitlines() if name.startswith("_sqlite3_")}
            if "sqlite3_open_v2" not in defined:
                raise SystemExit(f"{path}: missing bundled SQLite definitions")
            external -= defined
        else:
            dylibs = subprocess.check_output(["otool", "-L", path], text=True)
            if re.search(r"^\s*\S*/libsqlite3[^/ ]*\.dylib ", dylibs, re.M):
                raise SystemExit(f"{path}: runtime still links system SQLite")
        if external:
            raise SystemExit(f"{path}: bundled engine leaves external SQLite imports: {sorted(external)}")
        if SOURCE_ID not in path.read_bytes():
            raise SystemExit(f"{path}: missing the locked bundled SQLite source ID")
        print(f"{path.name} ({triple}): bundled SQLite 3.54.1", flush=True)

    symbols = set()
    for path in args.system_helper:
        external = imports(path)
        print(f"{path.name} ({triple}): {len(external)} required system SQLite symbols", flush=True)
        symbols.update(external)
    if not symbols:
        return
    # Apple's sqlite3.h carries API_AVAILABLE for newer functions, including
    # ones declared in the build SDK but absent from the target operating system.
    references = "\n".join(f"    (void)&{name};" for name in sorted(symbols))
    source = f"#include <sqlite3.h>\nvoid check(void) {{\n{references}\n}}\n"
    sysroot = subprocess.check_output(["xcrun", "--sdk", sdk, "--show-sdk-path"], text=True).strip()
    subprocess.run([
        "xcrun", "--sdk", sdk, "clang", "-target", triple, "-isysroot", sysroot,
        "-Werror=unguarded-availability", "-Wno-deprecated-declarations", "-x", "c", "-fsyntax-only", "-",
    ], input=source, text=True, check=True)


if __name__ == "__main__":
    main()
