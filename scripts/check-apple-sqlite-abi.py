# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check required system SQLite symbols against Apple's minimum-OS declarations."""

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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("files", type=Path, nargs="+")
    parser.add_argument("--nm", default="nm", help="use the compiler's llvm-nm for Rust archives")
    args = parser.parse_args()
    sdk, triple = TARGETS[args.target]
    arch = triple.split("-", 1)[0]
    symbols = set()
    for path in args.files:
        result = subprocess.run(
            [args.nm, "-arch", arch, "-um", path], capture_output=True, text=True,
        )
        if result.returncode:
            raise SystemExit(result.stderr or f"could not inspect {path}")
        # Weak references are guarded by their caller. A strong reference must
        # exist when dyld loads the binary, regardless of its deployment target.
        imports = re.findall(r"^\s*\(undefined\) external _(sqlite3_\w+)\b", result.stdout, re.M)
        print(f"{path.name} ({triple}): {len(set(imports))} required SQLite symbols", flush=True)
        symbols.update(imports)
    if not symbols:
        raise SystemExit("no required SQLite imports found in the runtime or app core")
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
