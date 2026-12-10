#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check which x86-64 Linux archive the installer picks for each C library; no network.

Runs the installer's own functions in `sh` over recorded `getconf GNU_LIBC_VERSION` and
`ldd --version` output.
"""
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile

installer = Path(sys.argv[1] if len(sys.argv) > 1 else "scripts/install.sh").resolve()
GLIBC = "x86_64-unknown-linux-gnu"
STATIC = "x86_64-unknown-linux-musl"


def glibc_ldd(banner, version):
    return (f"ldd ({banner}) {version}\n"
            "Copyright (C) 2024 Free Software Foundation, Inc.\n"
            "This is free software; see the source for copying conditions.  There is NO\n"
            "warranty; not even for MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.\n"
            "Written by Roland McGrath and Ulrich Drepper.\n")


MUSL_LDD = ("musl libc (x86_64)\nVersion 1.2.5\nDynamic Program Loader\n"
            "Usage: /lib/ld-musl-x86_64.so.1 [options] [--] pathname [args]\n")

# (name, getconf output, ldd output, target, sure, reason)
CASES = [(name, "", ldd, target, sure, reason) for name, ldd, target, sure, reason in [
    ("Ubuntu 20.04, glibc 2.31", glibc_ldd("Ubuntu GLIBC 2.31-0ubuntu9.16", "2.31"), STATIC, "sure",
     "glibc 2.31 is older than the 2.39 the glibc build needs"),
    ("RHEL 9, glibc 2.34", glibc_ldd("GNU libc", "2.34"), STATIC, "sure",
     "glibc 2.34 is older than the 2.39 the glibc build needs"),
    ("Ubuntu 22.04, glibc 2.35", glibc_ldd("Ubuntu GLIBC 2.35-0ubuntu3.8", "2.35"), STATIC, "sure",
     "glibc 2.35 is older than the 2.39 the glibc build needs"),
    ("Debian 12, glibc 2.36", glibc_ldd("Debian GLIBC 2.36-9+deb12u10", "2.36"), STATIC, "sure",
     "glibc 2.36 is older than the 2.39 the glibc build needs"),
    ("Ubuntu 24.04, glibc 2.39", glibc_ldd("Ubuntu GLIBC 2.39-0ubuntu8.4", "2.39"), GLIBC, "sure",
     "glibc 2.39 meets the 2.39 the glibc build needs"),
    ("Debian 13, glibc 2.41", glibc_ldd("Debian GLIBC 2.41-12", "2.41"), GLIBC, "sure",
     "glibc 2.41 meets the 2.39 the glibc build needs"),
    ("glibc 3.0", glibc_ldd("GNU libc", "3.0"), GLIBC, "sure", "glibc 3.0 meets the 2.39 the glibc build needs"),
    ("Alpine, musl ldd", MUSL_LDD, STATIC, "sure", "the C library is musl"),
    ("Fedora Rawhide, development glibc 2.40.9000", glibc_ldd("GNU libc", "2.40.9000"), GLIBC, "sure",
     "glibc 2.40 meets the 2.39 the glibc build needs"),
    ("glibc 2.36 with a carriage return", "ldd (GNU libc) 2.36\r\n", STATIC, "sure",
     "glibc 2.36 is older than the 2.39 the glibc build needs"),
    ("Gentoo, glibc 2.39", glibc_ldd("Gentoo 2.39-r9 (patchset 5)", "2.39"), GLIBC, "sure",
     "glibc 2.39 meets the 2.39 the glibc build needs"),
    ("no getconf or ldd", "", STATIC, "unsure", "neither getconf nor ldd reports the C library"),
    ("unrecognised ldd", "ldd: unknown option --version\n", STATIC, "unsure", "ldd reports no glibc version"),
    ("20-digit version", "ldd (GNU libc) 12345678901234567890.1\n", STATIC, "unsure",
     "ldd reports no glibc version"),
]] + [
    # getconf is asked first: glibc ships it compiled, while its ldd is a bash script.
    ("getconf, Debian 12", "glibc 2.36\n", "", STATIC, "sure", "glibc 2.36 is older than the 2.39 the glibc build needs"),
    ("getconf, Ubuntu 24.04, ldd missing bash", "glibc 2.39\n", "ldd: /bin/bash: not found\n", GLIBC, "sure",
     "glibc 2.39 meets the 2.39 the glibc build needs"),
    ("getconf, development glibc 2.40.9000", "glibc 2.40.9000\n", "", GLIBC, "sure",
     "glibc 2.40 meets the 2.39 the glibc build needs"),
    ("getconf wins over a stray ldd", "glibc 2.41\n", MUSL_LDD, GLIBC, "sure",
     "glibc 2.41 meets the 2.39 the glibc build needs"),
    ("getconf without the variable, musl ldd", "", MUSL_LDD, STATIC, "sure", "the C library is musl"),
]


# The installer's last line runs main; the tests load a copy without it.
lines = installer.read_text().splitlines(keepends=True)
assert lines[-1] == 'main "$@"\n', lines[-1]
functions = tempfile.NamedTemporaryFile("w", suffix=".sh", delete=False)
functions.write("".join(lines[:-1]))
functions.close()
# A stand-in uname for detect_target: Linux on x86-64 unless the test says otherwise.
UNAME = 'uname() { case "$1" in -s) echo "${TEST_OS:-Linux}" ;; -m) echo "${TEST_ARCH:-x86_64}" ;; esac; }'


def run(snippet, *args, **env):
    return subprocess.run(["sh", "-c", f". {functions.name}; {UNAME}; {snippet}", "sh", *args], text=True,
                          capture_output=True, env={**os.environ, **env}, timeout=10)


try:
    for name, getconf, ldd, target, sure, reason in CASES:
        done = run('linux_x86_64_target "$1" "$2" yes', getconf, ldd)
        assert done.returncode == 0, (name, done.stderr)
        assert done.stdout == f"{target}\t{sure}\t{reason}\n", (name, done.stdout)
        print(f"{name}: {target}, {sure} ({reason})")

    # glibc 2.39 or later without the system SQLite library gets the static build; older glibc
    # and musl choose as before.
    for getconf, target, reason in (
            ("glibc 2.39\n", STATIC, "glibc 2.39, but the system SQLite library is missing"),
            ("glibc 2.36\n", STATIC, "glibc 2.36 is older than the 2.39 the glibc build needs")):
        done = run('linux_x86_64_target "$1" "" no', getconf)
        assert done.stdout == f"{target}\tsure\t{reason}\n", done.stdout
        print(f"{getconf.strip()}, no SQLite library: {target} ({reason})")

    # The SQLite library is found from `ldconfig -p`, or without ldconfig in the library folders.
    LDCONFIG = ("1203 libs found in cache `/etc/ld.so.cache'\n"
                "\tlibsqlite3.so.0 (libc6,x86-64) => /lib/x86_64-linux-gnu/libsqlite3.so.0\n"
                "\tlibc.so.6 (libc6,x86-64, OS ABI: Linux 3.2.0) => /lib/x86_64-linux-gnu/libc.so.6\n")
    WITHOUT = "".join(line + "\n" for line in LDCONFIG.splitlines() if "sqlite" not in line)
    I386_ONLY = "1 libs found in cache\n\tlibsqlite3.so.0 (libc6) => /usr/lib/i386-linux-gnu/libsqlite3.so.0\n"
    with tempfile.TemporaryDirectory() as folders:
        with_library, without_library = Path(folders, "with"), Path(folders, "without")
        with_library.mkdir()
        without_library.mkdir()
        (with_library / "libsqlite3.so.0").write_bytes(b"")
        for name, ldconfig, folder, present in (
                ("ldconfig lists it", LDCONFIG, without_library, True),
                ("ldconfig does not list it", WITHOUT, with_library, False),
                ("ldconfig lists only a 32-bit copy", I386_ONLY, with_library, False),
                ("no ldconfig, library in a folder", "", with_library, True),
                ("no ldconfig, no library", "", without_library, False)):
            done = run('system_sqlite_present "$1" "$2"', ldconfig, str(folder))
            assert (done.returncode == 0) == present, (name, done)
            print(f"SQLite library, {name}: {'present' if present else 'missing'}")

    # An explicit target wins over detection; an unknown one, or one for another system, stops the install.
    done = run("detect_target", VAPOR_TARGET=GLIBC)
    assert done.stdout == f"{GLIBC}\tsure\tVAPOR_TARGET is set\n", done.stdout
    done = run("detect_target", VAPOR_TARGET="x86_64-pc-windows-msvc")
    assert done.returncode != 0 and "unsupported VAPOR_TARGET" in done.stderr, done
    for target, system, arch in (("aarch64-apple-darwin", "Linux", "x86_64"), (GLIBC, "Darwin", "arm64"),
                                 (STATIC, "Linux", "aarch64"), ("aarch64-unknown-linux-musl", "Linux", "x86_64")):
        done = run("detect_target", VAPOR_TARGET=target, TEST_OS=system, TEST_ARCH=arch)
        assert done.returncode != 0 and done.stdout == "", done
        assert f"VAPOR_TARGET={target} does not run on {system}/{arch}; builds for this system: " in done.stderr, done
        print(f"refused: {done.stderr.strip()}")
finally:
    os.unlink(functions.name)
# The installer's floor is the one the release check holds the glibc build to.
floor = re.search(r"^GLIBC_FLOOR=(\d+)\.(\d+)$", installer.read_text(), re.M)
checked = re.search(r"newest > \((\d+), (\d+)\)", (installer.parent / "check-linux-gnu-abi.py").read_text())
assert floor and checked and floor.groups() == checked.groups(), (floor, checked)
print(f"installer floor glibc {'.'.join(floor.groups())} matches check-linux-gnu-abi.py")
