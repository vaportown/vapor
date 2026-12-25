#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the whole installer for an x86-64 Linux system against stand-in releases; no network.

Stand-in `uname`, `getconf`, `ldd`, `ldconfig`, and `curl` come first in PATH; `curl` serves a
temporary release folder and can fail a named asset. Every failure must exit nonzero and
leave a working install byte for byte as it was.
"""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import hashlib
import io
import os
import select
import subprocess
import sys
import tarfile
import tempfile
import time

installer = Path(sys.argv[1] if len(sys.argv) > 1 else "scripts/install.sh").resolve()
VERSION = "v0.7.7"
GLIBC = "x86_64-unknown-linux-gnu"
STATIC = "x86_64-unknown-linux-musl"
NAMES = ("vapor", "vapord", "vapor-plugin-host", "vapor-trail-0.3.1")


def executable(path, body):
    path.write_text(body)
    path.chmod(0o755)


def archive(target, cli=None):
    """A release archive whose programs print their target unless a test supplies the CLI."""
    directory = f"vapor-{VERSION}-{target}"
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w:gz") as package:
        def add(name, body, link=None):
            info = tarfile.TarInfo(f"{directory}/{name}")
            info.mode = 0o755
            if link:
                info.type, info.linkname = tarfile.LNKTYPE, f"{directory}/{link}"
            else:
                info.size = len(body)
            package.addfile(info, io.BytesIO(body) if body else None)
        add("vapor", cli or f"#!/bin/sh\necho 'vapor {target}'\n".encode())
        add("vapord", b"", link="vapor")
        add("vapor-plugin-host", f"#!/bin/sh\necho 'host {target}'\n".encode())
        add("vapor-trail-0.3.1", b"Trail fixture")
    return data.getvalue()


def release(folder, targets, corrupt=None, sums_text=None, cli=None):
    folder.mkdir()
    sums = []
    for target in targets:
        name = f"vapor-{VERSION}-{target}.tar.gz"
        body = archive(target, cli)
        (folder / name).write_bytes(body + b"tampered" if target == corrupt else body)
        sums.append(f"{hashlib.sha256(body).hexdigest()}  {name}\n")
    text = "".join(sums)
    (folder / "SHA256SUMS").write_text(sums_text(text) if sums_text else text)


def snapshot(folder):
    return {path.name: path.read_bytes() for path in sorted(folder.iterdir())}


LDCONFIG = "\tlibsqlite3.so.0 (libc6,x86-64) => /lib/x86_64-linux-gnu/libsqlite3.so.0\n"
NO_SQLITE = "\tlibc.so.6 (libc6,x86-64) => /lib/x86_64-linux-gnu/libc.so.6\n"


def terminal_output(screen, finished, timeout):
    # Drain the terminal during the install so a full buffer cannot stall a write.
    # Closing the slave can discard the last line on macOS. Signal completion on
    # a separate pipe and read any queued output before closing the terminal.
    deadline = time.monotonic() + timeout
    output = bytearray()
    while True:
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError("Installer terminal stayed open")
        ready, _, _ = select.select([screen, finished], [], [], left)
        if screen in ready:
            output.extend(screen.read(16384))
        elif finished in ready:
            return output.decode(errors="replace")


def run(root, release_folder, getconf="", ldd="", fail="", target="", ldconfig=LDCONFIG,
        args=(), terminal=False):
    tools = root / "tools"
    tools.mkdir(exist_ok=True)
    # A second copy on PATH must never run in place of the installed CLI.
    executable(tools / "vapor", '#!/bin/sh\nexit 83\n')
    executable(tools / "uname", '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n')
    # An empty answer is a command that fails, as on a system without it.
    executable(tools / "getconf", f"#!/bin/sh\nprintf '%s' '{getconf}'\n[ -n '{getconf}' ]\n")
    executable(tools / "ldd", f"#!/bin/sh\nprintf '%s' '{ldd}' >&2\nexit 1\n")
    executable(tools / "ldconfig", f"#!/bin/sh\nprintf '{ldconfig}'\n")
    executable(tools / "curl", r"""#!/bin/sh
url=""
out=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) out="$2"; shift ;;
        https://*) url="$1" ;;
    esac
    shift
done
if [ "$url" = 'https://vapor.town/api/update/check?product=vapor&version=0.7.7&channel=stable&os=linux&arch=x86_64&install=script' ]; then
    printf '%s\n' '{"blocked":[]}' > "$out"
    exit 0
fi
name="${url##*/}"
echo "$name" >> "$TEST_CURL_LOG"
if [ "$name" = "$TEST_FAIL" ]; then
    echo "curl: (56) Recv failure: Connection reset by peer" >&2
    exit 56
fi
[ -f "$TEST_RELEASE/$name" ] || { echo "curl: (22) The requested URL returned error: 404" >&2; exit 22; }
exec cp "$TEST_RELEASE/$name" "$out"
""")
    log = root / "curl.log"
    log.write_text("")
    env = {"PATH": f"{tools}{os.pathsep}{os.environ['PATH']}", "HOME": str(root), "TMPDIR": str(root),
           "VAPOR_VERSION": VERSION, "VAPOR_INSTALL_DIR": str(root / "bin"), "TEST_RELEASE": str(release_folder),
           "TEST_FAIL": fail, "TEST_CURL_LOG": str(log)}
    if target:
        env["VAPOR_TARGET"] = target
    if terminal:
        timeout = 60
        master, slave = os.openpty()
        with os.fdopen(master, "rb", buffering=0) as screen, os.fdopen(slave, "rb+", buffering=0) as tty:
            read_fd, write_fd = os.pipe()
            with os.fdopen(read_fd, "rb") as finished, ThreadPoolExecutor(1) as reader:
                with os.fdopen(write_fd, "wb"):
                    output = reader.submit(terminal_output, screen, finished, timeout)
                    done = subprocess.run(["sh", "-c", installer.read_text(), "sh", *args], env=env,
                                          stdin=tty, stdout=tty, stderr=subprocess.PIPE, text=True, timeout=timeout)
                done.stdout = output.result()
    else:
        done = subprocess.run(["sh", str(installer), *args], env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, timeout=60)
    return done, log.read_text().split()


def working_install(root):
    """A previous install that runs: the test checks it survives every failure untouched."""
    installed = root / "bin"
    installed.mkdir()
    executable(installed / "vapor", "#!/bin/sh\necho 'previous working vapor'\n")
    os.link(installed / "vapor", installed / "vapord")
    executable(installed / "vapor-plugin-host", "#!/bin/sh\necho 'previous host'\n")
    (installed / "vapor-trail-0.3.1").write_bytes(b"previous Trail")
    return snapshot(installed)


def installed_target(root):
    return subprocess.check_output([str(root / "bin" / "vapor")], text=True).split()[1]


DEBIAN_12_LDD = "ldd (Debian GLIBC 2.36-9+deb12u10) 2.36"
MUSL_LDD = "musl libc (x86_64)\nVersion 1.2.5"
NO_BUILD = (f"vapor install error: release {VERSION} has no build for this system ({{}}). A later release may have "
            "one: set VAPOR_VERSION to its tag (releases are listed at https://github.com/vaportown/vapor/releases), "
            f"or set VAPOR_TARGET={GLIBC} to install this release's glibc build anyway, which may not start here.")
DAMAGED = f"vapor install error: SHA256SUMS for {VERSION} is damaged; the download may be incomplete, so run the installer again"
STATIC_NAME = f"vapor-{VERSION}-{STATIC}.tar.gz"


def duplicate(text):
    """The static archive again, with a different digest."""
    return text + "0" * 64 + "  " + STATIC_NAME + "\n"


def substring(text):
    """Only longer names that contain the static archive's name."""
    return "".join(line.replace(STATIC_NAME, STATIC_NAME + ".sig") + line.replace(STATIC_NAME, "old-" + STATIC_NAME)
                   if STATIC_NAME in line else line for line in text.splitlines(keepends=True))

FAILURES = [
    # (name, release targets, getconf, ldd, failing asset, corrupt target, error line[, SHA256SUMS edit, ldconfig])
    ("(b) release without the static build, glibc 2.36", [GLIBC], "glibc 2.36", "", "", None,
     NO_BUILD.format("glibc 2.36 is older than the 2.39 the glibc build needs")),
    ("(b) release without the static build, glibc 2.36 from ldd", [GLIBC], "", DEBIAN_12_LDD, "", None,
     NO_BUILD.format("glibc 2.36 is older than the 2.39 the glibc build needs")),
    ("(b) release without the static build, musl", [GLIBC], "", MUSL_LDD, "", None,
     NO_BUILD.format("the C library is musl")),
    ("(c) static download fails", [GLIBC, STATIC], "glibc 2.36", "", f"vapor-{VERSION}-{STATIC}.tar.gz", None,
     f"vapor install error: failed to download https://github.com/vaportown/vapor/releases/download/{VERSION}/"
     f"vapor-{VERSION}-{STATIC}.tar.gz after 3 attempts"),
    ("(c) static archive fails its checksum", [GLIBC, STATIC], "", MUSL_LDD, "", STATIC,
     f"vapor install error: checksum mismatch for vapor-{VERSION}-{STATIC}.tar.gz: expected "),
    ("SHA256SUMS download fails", [GLIBC, STATIC], "", MUSL_LDD, "SHA256SUMS", None,
     "vapor install error: failed to download https://github.com/vaportown/vapor/releases/download/"
     f"{VERSION}/SHA256SUMS after 3 attempts"),
    ("VAPOR_TARGET names a build the release lacks", [GLIBC], "glibc 2.36", "", "", None,
     f"vapor install error: release {VERSION} has no vapor-{VERSION}-{STATIC}.tar.gz (not in its SHA256SUMS)"),
    ("(b) release without the static build, glibc 2.39 but no SQLite library", [GLIBC], "glibc 2.39", "", "", None,
     NO_BUILD.format("glibc 2.39, but the system SQLite library is missing") +
     " Or install the system's SQLite runtime library (libsqlite3.so.0) and run the installer again.", None, NO_SQLITE),
    ("SHA256SUMS empty", [GLIBC, STATIC], "glibc 2.36", "", "", None, DAMAGED + " (it is empty)", lambda text: ""),
    ("SHA256SUMS empty, no C library identified", [GLIBC], "", "", "", None, DAMAGED + " (it is empty)",
     lambda text: ""),
    ("SHA256SUMS cut off inside a line", [GLIBC, STATIC], "glibc 2.36", "", "", None,
     DAMAGED + " (its last line is cut off)", lambda text: text[:text.index(STATIC_NAME) + 20]),
    ("SHA256SUMS cut off inside a digest, no C library identified", [GLIBC], "", "", "", None,
     DAMAGED + " (line 1 is not a digest and a file name)", lambda text: text[:30] + "\n"),
    ("SHA256SUMS lists the static archive twice", [GLIBC, STATIC], "glibc 2.36", "", "", None,
     DAMAGED + f" (it lists {STATIC_NAME} more than once)", duplicate),
    ("SHA256SUMS names the static archive only inside longer names", [GLIBC, STATIC], "glibc 2.36", "", "", None,
     NO_BUILD.format("glibc 2.36 is older than the 2.39 the glibc build needs"), substring),
]

with tempfile.TemporaryDirectory(prefix="vapor-release-choice-") as temp:
    base = Path(temp).resolve()
    root = base / "new host"
    root.mkdir()
    release(root / "release", [STATIC], cli=b"""#!/bin/sh
set -eu
test -t 0 && test -t 1 || exit 20
test "$#" = 0
test "$0" = "$VAPOR_INSTALL_DIR/vapor"
test "$(command -v vapor)" = "$0"
test -f "$HOME/.config/vapor/install.json"
for stage in "$VAPOR_INSTALL_DIR"/.vapor-install.*; do test ! -e "$stage"; done
# The first screen can exceed a terminal buffer even with a short temporary path.
printf '%65536s' ''
echo "First screen"
echo opened >> "$HOME/launches"
exit 42
""")
    for args, terminal in ((["--open"], False), (["--opne"], True), (["--open", "extra"], True)):
        done, fetched = run(root, root / "release", args=args, terminal=terminal)
        assert done.returncode != 0 and not fetched and not (root / "bin").exists(), (args, done)
    launches = root / "launches"
    for attempt in (1, 2):
        done, _ = run(root, root / "release", args=["--open"], terminal=True)
        assert done.returncode == 42 and launches.read_text().splitlines() == ["opened"] * attempt, done
        assert done.stdout.rstrip().endswith("First screen")
    done, _ = run(root, root / "release", terminal=True)
    assert done.returncode == 0 and launches.read_text().splitlines() == ["opened"] * 2, done
    release(root / "damaged", [STATIC], corrupt=STATIC)
    done, _ = run(root, root / "damaged", args=["--open"], terminal=True)
    assert "checksum mismatch" in done.stderr and done.returncode == 1, done
    assert launches.read_text().splitlines() == ["opened"] * 2
    print("PASS: --open launches the installed CLI only after a successful install in a terminal")

    for index, (name, targets, getconf, ldd, fail, corrupt, error, *extra) in enumerate(FAILURES):
        sums_text = extra[0] if extra else None
        ldconfig = extra[1] if len(extra) > 1 else LDCONFIG
        root = base / f"failure-{index}"
        root.mkdir()
        release(root / "release", targets, corrupt, sums_text)
        before = working_install(root)
        done, fetched = run(root, root / "release", getconf, ldd, fail,
                            target=STATIC if name.startswith("VAPOR_TARGET") else "", ldconfig=ldconfig)
        assert done.returncode != 0, (name, done.stdout, done.stderr)
        last = done.stderr.strip().splitlines()[-1]
        assert last == error if not error.endswith("expected ") else last.startswith(error), (name, done.stderr)
        assert snapshot(root / "bin") == before, (name, "the previous install changed")
        assert (root / "bin" / "vapor").samefile(root / "bin" / "vapord"), name
        assert installed_target(root) == "working", name
        assert fetched[0] == "SHA256SUMS", (name, fetched)
        if fail:
            assert fetched.count(fail) == 3, (name, fetched)
        assert f"{GLIBC}.tar.gz" not in " ".join(fetched), (name, "fetched the glibc build", fetched)
        print(f"{name}: exit {done.returncode}, previous install kept: {done.stderr.strip().splitlines()[-1]}")

    # (a) Nothing identifies the C library and the release has only the glibc build: install it, saying so.
    root = base / "unsure"
    root.mkdir()
    release(root / "release", [GLIBC])
    working_install(root)
    done, fetched = run(root, root / "release", "", "")
    assert done.returncode == 0, done
    assert (f"Release {VERSION} has no static x86-64 archive; installing {GLIBC}, which needs glibc 2.39 "
            "or later...") in done.stdout.splitlines(), done.stdout
    assert installed_target(root) == GLIBC and fetched == ["SHA256SUMS", f"vapor-{VERSION}-{GLIBC}.tar.gz"]
    print(f"(a) no C library reported, glibc-only release: exit 0, installed {GLIBC}")

    # With the static build in the release, the same systems get it; an override forces the glibc build.
    for name, getconf, ldd, target, expected, ldconfig in (
            ("glibc 2.36", "glibc 2.36", "", "", STATIC, LDCONFIG), ("musl", "", MUSL_LDD, "", STATIC, LDCONFIG),
            ("nothing reported", "", "", "", STATIC, LDCONFIG), ("glibc 2.39", "glibc 2.39", "", "", GLIBC, LDCONFIG),
            ("glibc 2.39 without the SQLite library", "glibc 2.39", "", "", STATIC, NO_SQLITE),
            ("glibc 2.36 with VAPOR_TARGET", "glibc 2.36", "", GLIBC, GLIBC, LDCONFIG)):
        root = base / f"choice-{name.replace(' ', '-')}"
        root.mkdir()
        release(root / "release", [GLIBC] if target else [GLIBC, STATIC])
        working_install(root)
        done, fetched = run(root, root / "release", getconf, ldd, target=target, ldconfig=ldconfig)
        assert done.returncode == 0, (name, done)
        assert installed_target(root) == expected, name
        assert fetched == ["SHA256SUMS", f"vapor-{VERSION}-{expected}.tar.gz"], (name, fetched)
        print(f"{name}: installed {expected}")
print("PASS: the installer decides from SHA256SUMS, refuses a build that cannot start, and keeps the previous install")
