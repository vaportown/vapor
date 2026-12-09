#!/usr/bin/env python3
"""Check which x86-64 Linux archive the installer picks for each C library; no network.

Runs the installer's own functions in `sh` over recorded `ldd --version` output.
"""
from pathlib import Path
import os
import re
import subprocess
import sys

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

CASES = [
    ("Ubuntu 20.04, glibc 2.31", glibc_ldd("Ubuntu GLIBC 2.31-0ubuntu9.16", "2.31"), STATIC,
     "glibc 2.31 is older than the 2.39 the glibc build needs"),
    ("RHEL 9, glibc 2.34", glibc_ldd("GNU libc", "2.34"), STATIC,
     "glibc 2.34 is older than the 2.39 the glibc build needs"),
    ("Ubuntu 22.04, glibc 2.35", glibc_ldd("Ubuntu GLIBC 2.35-0ubuntu3.8", "2.35"), STATIC,
     "glibc 2.35 is older than the 2.39 the glibc build needs"),
    ("Debian 12, glibc 2.36", glibc_ldd("Debian GLIBC 2.36-9+deb12u10", "2.36"), STATIC,
     "glibc 2.36 is older than the 2.39 the glibc build needs"),
    ("Ubuntu 24.04, glibc 2.39", glibc_ldd("Ubuntu GLIBC 2.39-0ubuntu8.4", "2.39"), GLIBC,
     "glibc 2.39 meets the 2.39 the glibc build needs"),
    ("Debian 13, glibc 2.41", glibc_ldd("Debian GLIBC 2.41-12", "2.41"), GLIBC,
     "glibc 2.41 meets the 2.39 the glibc build needs"),
    ("glibc 3.0", glibc_ldd("GNU libc", "3.0"), GLIBC, "glibc 3.0 meets the 2.39 the glibc build needs"),
    ("Alpine, musl ldd", MUSL_LDD, STATIC, "the C library is musl"),
    ("no ldd", "", STATIC, "no ldd reports the C library"),
    ("unrecognised ldd", "ldd: unknown option --version\n", STATIC, "ldd reports no glibc version"),
]


def run(snippet, *args, **env):
    return subprocess.run(["sh", "-c", f". {installer}; {snippet}", "sh", *args], text=True, capture_output=True,
                          env={**os.environ, "VAPOR_INSTALL_FUNCTIONS_ONLY": "1", **env}, timeout=10)


for name, ldd, target, reason in CASES:
    done = run('linux_x86_64_target "$1"', ldd)
    assert done.returncode == 0, (name, done.stderr)
    assert done.stdout == f"{target}\t{reason}\n", (name, done.stdout)
    print(f"{name}: {target} ({reason})")

# An explicit target wins over detection; an unknown one stops the install.
done = run("detect_target", VAPOR_TARGET=GLIBC)
assert done.stdout == f"{GLIBC}\tVAPOR_TARGET is set\n", done.stdout
done = run("detect_target", VAPOR_TARGET="x86_64-pc-windows-msvc")
assert done.returncode != 0 and "unsupported VAPOR_TARGET" in done.stderr, done

# The installer's floor is the one the release check holds the glibc build to.
floor = re.search(r"^GLIBC_FLOOR=(\d+)\.(\d+)$", installer.read_text(), re.M)
checked = re.search(r"newest > \((\d+), (\d+)\)", (installer.parent / "check-linux-gnu-abi.py").read_text())
assert floor and checked and floor.groups() == checked.groups(), (floor, checked)
print(f"installer floor glibc {'.'.join(floor.groups())} matches check-linux-gnu-abi.py")
