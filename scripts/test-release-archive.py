# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise the exact distribution archive from this checkout."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import tomllib
import zlib

parser = argparse.ArgumentParser(description=__doc__)
mode = parser.add_mutually_exclusive_group()
mode.add_argument(
    "--package-only",
    action="store_true",
    help="verify archive layout, ABI, size budgets, versions, and isolated daemon health without repeating consumer E2E suites",
)
mode.add_argument("--recovery", action="store_true", help="rehearse Rex recovery and upgrades with pinned releases")
mode.add_argument("--mac-app", action="store_true", help="build and test Vapor.app with the packaged Mac programs")
parser.add_argument("target")
args = parser.parse_args()
if args.mac_app and args.target != "aarch64-apple-darwin":
    parser.error("--mac-app needs the Mac archive")

tag = "v" + tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
trail_version, = (line.removeprefix("version=") for line in Path("scripts/stage-trail.sh").read_text().splitlines()
                  if line.startswith("version="))
trail = f"vapor-trail-{trail_version}"
target = args.target
archive = Path("dist") / f"vapor-{tag}-{target}.tar.gz"
source = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True, timeout=10).strip()


with tempfile.TemporaryDirectory(prefix="vapor-release-", dir="/tmp") as temporary:
    root = Path(temporary)
    home = root / "home"
    home.mkdir()
    os.environ.update(HOME=str(home), DO_NOT_TRACK="1", VAPOR_DISABLE_UPDATES="1")
    extracted = root / f"vapor-{tag}-{target}"
    with tarfile.open(archive) as package:
        members = package.getmembers()
        expected = {
            f"{extracted.name}/{name}" for name in
            ("vapor", "vapord", "vapor-plugin-host", trail, "LICENSE", "LobeHub-LICENSE.txt", "Blood-LICENSE.txt", "README.md", "SOURCE_COMMIT")
        }
        assert {item.name.rstrip("/") for item in members} == expected
        assert len(members) == len(expected)
        for index, item in enumerate(members):
            if item.name == f"{extracted.name}/vapord":
                assert item.islnk() and item.linkname == f"{extracted.name}/vapor"
                assert any(prior.name == item.linkname and prior.isfile() for prior in members[:index])
            else:
                assert item.isfile(), item.name
        package.extractall(root, filter="data")
    assert (extracted / "vapor").samefile(extracted / "vapord")
    assert not (extracted / "vapor").samefile(extracted / "vapor-plugin-host")
    assert (extracted / "SOURCE_COMMIT").read_text().strip() == source
    assert (extracted / "LICENSE").read_bytes() == Path("LICENSE").read_bytes()
    assert (extracted / "Blood-LICENSE.txt").read_bytes() == Path("blood/Blood-LICENSE.txt").read_bytes()
    marks = Path("crates/vapor-home/src/marks/LobeHub-LICENSE.txt")
    assert (extracted / marks.name).read_bytes() == marks.read_bytes()
    if args.mac_app:
        # [settings.first-run] Use the programs from this archive for the
        # distribution check. The packaging job tests the programs themselves.
        app = root / "Vapor.app"
        subprocess.run(["bash", "scripts/build-mac-app.sh", app], check=True,
                       env=dict(os.environ, VAPOR_MAC_BUILD="1", VAPOR_MAC_RUNTIME=str(extracted)))
        subprocess.run([sys.executable, "-I", "scripts/test-mac-app-install.py", app,
                        "--bundled", "--distribution"], check=True)
        subprocess.run([app / "Contents/MacOS/Vapor", "--self-test"], check=True)
        sys.exit(0)
    if os.environ.get("VAPOR_SIZE_MODE"):
        assert os.environ["VAPOR_BUILD_COMMIT"] == source
    # Surface size deltas before subprocess smoke tests. Keep the original
    # ABI and help checks even when the size check fails.
    sizes = subprocess.run([sys.executable, "scripts/runtime-sizes.py", target, str(extracted)], timeout=30)
    vapor_bytes = (extracted / "vapor").read_bytes()
    assert b"/registry/src/index.crates.io-" not in vapor_bytes, "runtime embeds the runner's Cargo registry path"
    if target == "aarch64-apple-darwin":
        subprocess.run([
            sys.executable, "scripts/check-apple-sqlite-abi.py",
            extracted / "vapor", extracted / "vapor-plugin-host",
            extracted / trail,
            *(["--field", Path("target") / target / "release/vapor-field"] if args.package_only else []),
        ], check=True, timeout=45)
        # The job that built `vapor` still has the helpers that it put inside.
        if args.package_only:
            for name, env in (("vapor-voice", "VAPOR_VOICE"), ("vapor-guide", "VAPOR_GUIDE")):
                original = Path(os.environ[env]).read_bytes()
                header = name.encode() + b"\0" + len(original).to_bytes(4, "little")
                start = vapor_bytes.index(header) + len(header)
                stream = zlib.decompressobj()
                restored = stream.decompress(memoryview(vapor_bytes)[start:], len(original) + 1)
                assert original and stream.eof and restored == original, f"vapor lacks the exact signed {name}"
                print(f"vapor carries {name}: {len(restored)} bytes, SHA-256 {hashlib.sha256(restored).hexdigest()}")
    executables = [str(extracted / name) for name in ("vapor", "vapor-plugin-host", trail)]
    expected_help = Path("crates/vapor/tests/golden/help.txt").read_text().replace("{VERSION}", tag[1:], 1)
    actual_help = subprocess.check_output([executables[0], "--help"], text=True, timeout=10)
    assert actual_help == expected_help, "the packaged CLI commands differ from this checkout"
    subprocess.run([sys.executable, "scripts/test-install-managed.py", executables[0], tag[1:]],
                   check=True, timeout=45)
    if target == "x86_64-unknown-linux-gnu":
        subprocess.run([sys.executable, "scripts/check-linux-gnu-abi.py", *executables], check=True)
        # The static check must reject the glibc build, or it would prove nothing for musl.
        rejected = subprocess.run(["sh", "scripts/check-static-binary.sh", executables[0]], capture_output=True, text=True)
        assert rejected.returncode != 0, rejected.stdout
        print(f"check-static-binary.sh rejects the glibc build: {rejected.stderr.strip()}")
        # Past `file`, its readelf checks must catch what `file` would miss. A stand-in `file`
        # calls every input static; the glibc vapor still has an interpreter, and the system
        # SQLite it loads, a shared library, has no interpreter but needs libc.
        sqlite = next(line.split("=>")[1].split()[0] for line in
                      subprocess.check_output(["ldd", executables[0]], text=True).splitlines()
                      if line.strip().startswith("libsqlite3.so"))
        with tempfile.TemporaryDirectory(prefix="vapor-file-") as stand_in:
            (Path(stand_in) / "file").write_text(
                "#!/bin/sh\necho 'ELF 64-bit LSB pie executable, x86-64, static-pie linked, stripped'\n")
            (Path(stand_in) / "file").chmod(0o755)
            env = {**os.environ, "PATH": f"{stand_in}{os.pathsep}{os.environ['PATH']}"}
            for path, reason in ((executables[0], "requests a program interpreter"),
                                 (sqlite, "needs shared libraries")):
                rejected = subprocess.run(["sh", "scripts/check-static-binary.sh", path],
                                          capture_output=True, text=True, env=env)
                assert rejected.returncode != 0 and rejected.stderr.strip().endswith(f"{path}: {reason}"), rejected
                print(f"check-static-binary.sh past a static `file` answer: {rejected.stderr.strip()}")
    elif target.endswith("-linux-musl"):
        subprocess.run(["sh", "scripts/check-static-binary.sh", *executables], check=True)
    sizes.check_returncode()
    assert (extracted / "SOURCE_COMMIT").read_text().strip() == source
    for name in ("vapor", "vapord"):
        version = subprocess.check_output([str(extracted / name), "--version"], text=True, timeout=10).strip()
        assert version == f"{name} {tag[1:]}", version
    assert subprocess.check_output([str(extracted / "vapor"), "desktop", "--protocol"], text=True, timeout=10).strip() == "1"
    assert subprocess.check_output([str(extracted / "vapor"), "trail", "--version"], text=True, timeout=10).strip() == f"vapor-trail {trail_version}"
    if not args.package_only:
        suites = [
            ("test-runtime-footprint.py", extracted),
            ("test-daemon-restart-guard.py", extracted / "vapor"),
            ("test-daemon-restart.py", extracted),
            ("test-install.py", "scripts/install.sh", extracted / "vapord", extracted / "vapor"),
            ("test-trail.py", extracted),
        ]
        if target == "x86_64-unknown-linux-gnu":
            suites.extend([
                ("test-install-target.py",),
                ("test-install-release-choice.py",),
                ("test-install-concurrency.py", "scripts/install.sh", extracted),
            ])
        if args.recovery:
            suites.append(("trial/recovery.py", extracted))
        # A release build takes long, so one run shows every suite that fails.
        failed = []
        for script, *arguments in suites:
            try:
                timeout = 300 if script == "trial/recovery.py" else 120
                subprocess.run([sys.executable, "-B", f"scripts/{script}", *arguments], check=True, timeout=timeout)
            except subprocess.SubprocessError as error:
                failed.append(f"{script}: {type(error).__name__}")
        assert not failed, failed
    sock = root / "smoke.sock"
    daemon = subprocess.Popen([
        str(extracted / "vapord"), "--socket", str(sock),
        "--state", str(root / "pool.json"),
        "--probe-interval-secs", "0",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    try:
        ready = queue.Queue()
        threading.Thread(target=lambda: ready.put(daemon.stderr.readline()), daemon=True).start()
        line = ready.get(timeout=10)
        assert "listening on unix://" in line, line
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
            client.settimeout(5)
            client.connect(str(sock))
            client.sendall(b"GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            response = b""
            while chunk := client.recv(65536):
                response += chunk
        headers, body = response.split(b"\r\n\r\n", 1)
        assert headers.startswith(b"HTTP/1.1 200"), headers
        assert json.loads(body)["version"] == tag[1:]
        print(f"Verified {target}: archive provenance, both versions, isolated daemon health")
    finally:
        if daemon.poll() is None:
            daemon.terminate()
        daemon.wait(timeout=10)
        daemon.stderr.close()
    assert daemon.returncode == 0, daemon.returncode
