#!/usr/bin/env python3
"""Run the whole installer for an x86-64 Linux system against stand-in releases; no network.

Stand-in `uname`, `getconf`, `ldd`, and `curl` come first in PATH; `curl` serves a
temporary release folder and can fail a named asset. Every failure must exit nonzero and
leave a working install byte for byte as it was.
"""
from pathlib import Path
import hashlib
import io
import os
import subprocess
import sys
import tarfile
import tempfile

installer = Path(sys.argv[1] if len(sys.argv) > 1 else "scripts/install.sh").resolve()
VERSION = "v0.7.7"
GLIBC = "x86_64-unknown-linux-gnu"
STATIC = "x86_64-unknown-linux-musl"
NAMES = ("vapor", "vapord", "vapor-plugin-host", "vapor-trail-0.3.1")


def executable(path, body):
    path.write_text(body)
    path.chmod(0o755)


def archive(target):
    """A release archive whose programs print the target they were built for."""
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
        add("vapor", f"#!/bin/sh\necho 'vapor {target}'\n".encode())
        add("vapord", b"", link="vapor")
        add("vapor-plugin-host", f"#!/bin/sh\necho 'host {target}'\n".encode())
        add("vapor-trail-0.3.1", b"Trail fixture")
    return data.getvalue()


def release(folder, targets, corrupt=None):
    folder.mkdir()
    sums = []
    for target in targets:
        name = f"vapor-{VERSION}-{target}.tar.gz"
        body = archive(target)
        (folder / name).write_bytes(body + b"tampered" if target == corrupt else body)
        sums.append(f"{hashlib.sha256(body).hexdigest()}  {name}\n")
    (folder / "SHA256SUMS").write_text("".join(sums))


def snapshot(folder):
    return {path.name: path.read_bytes() for path in sorted(folder.iterdir())}


def run(root, release_folder, getconf="", ldd="", fail="", target=""):
    tools = root / "tools"
    tools.mkdir(exist_ok=True)
    executable(tools / "uname", '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n')
    # An empty answer is a command that fails, as on a system without it.
    executable(tools / "getconf", f"#!/bin/sh\nprintf '%s' '{getconf}'\n[ -n '{getconf}' ]\n")
    executable(tools / "ldd", f"#!/bin/sh\nprintf '%s' '{ldd}' >&2\nexit 1\n")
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
    done = subprocess.run(["sh", str(installer)], env=env, capture_output=True, text=True, timeout=60)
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
NO_BUILD = (f"vapor install error: release {VERSION} has no build for this system ({{}}). Releases after v0.7.7 "
            "add a static x86-64 build: install a later release (VAPOR_VERSION selects one), or set "
            f"VAPOR_TARGET={GLIBC} to install this release's glibc build anyway.")

FAILURES = [
    # (name, release targets, getconf, ldd, failing asset, corrupt target, error line)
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
]

with tempfile.TemporaryDirectory(prefix="vapor-release-choice-") as temp:
    base = Path(temp).resolve()
    for index, (name, targets, getconf, ldd, fail, corrupt, error) in enumerate(FAILURES):
        root = base / f"failure-{index}"
        root.mkdir()
        release(root / "release", targets, corrupt)
        before = working_install(root)
        done, fetched = run(root, root / "release", getconf, ldd, fail,
                            target=STATIC if name.startswith("VAPOR_TARGET") else "")
        assert done.returncode != 0, (name, done.stdout, done.stderr)
        assert done.stderr.strip().splitlines()[-1].startswith(error), (name, done.stderr)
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
    for name, getconf, ldd, target, expected in (
            ("glibc 2.36", "glibc 2.36", "", "", STATIC), ("musl", "", MUSL_LDD, "", STATIC),
            ("nothing reported", "", "", "", STATIC), ("glibc 2.39", "glibc 2.39", "", "", GLIBC),
            ("glibc 2.36 with VAPOR_TARGET", "glibc 2.36", "", GLIBC, GLIBC)):
        root = base / f"choice-{name.replace(' ', '-')}"
        root.mkdir()
        release(root / "release", [GLIBC] if target else [GLIBC, STATIC])
        working_install(root)
        done, fetched = run(root, root / "release", getconf, ldd, target=target)
        assert done.returncode == 0, (name, done)
        assert installed_target(root) == expected, name
        assert fetched == ["SHA256SUMS", f"vapor-{VERSION}-{expected}.tar.gz"], (name, fetched)
        print(f"{name}: installed {expected}")
print("PASS: the installer decides from SHA256SUMS, refuses a build that cannot start, and keeps the previous install")
