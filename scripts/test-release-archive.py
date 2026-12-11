# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise the exact distribution archive from this checkout."""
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

tag = "v" + tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
target = sys.argv[1]
archive = Path("dist") / f"vapor-{tag}-{target}.tar.gz"
source = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True, timeout=10).strip()
with tempfile.TemporaryDirectory(prefix="vapor-release-") as temporary:
    root = Path(temporary)
    extracted = root / f"vapor-{tag}-{target}"
    with tarfile.open(archive) as package:
        members = package.getmembers()
        expected = {
            f"{extracted.name}/{name}" for name in
            ("vapor", "vapord", "vapor-plugin-host", "vapor-trail-0.6.2", "LICENSE", "README.md", "SOURCE_COMMIT")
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
    if target == "aarch64-apple-darwin":
        subprocess.run([
            sys.executable, "scripts/check-apple-sqlite-abi.py", target,
            extracted / "vapor", extracted / "vapor-plugin-host",
            "--system-helper", extracted / "vapor-trail-0.6.2",
        ], check=True, timeout=45)
    executables = [str(extracted / name) for name in ("vapor", "vapor-plugin-host", "vapor-trail-0.6.2")]
    expected_help = Path("crates/vapor/tests/golden/help.txt").read_text().replace("{VERSION}", tag[1:], 1)
    actual_help = subprocess.check_output([executables[0], "--help"], text=True, timeout=10)
    assert actual_help == expected_help, "the packaged CLI commands differ from this checkout"
    if target == "x86_64-unknown-linux-gnu":
        subprocess.run([sys.executable, "scripts/test-passive-host-health.py", str(extracted / "vapor")], check=True, timeout=20)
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
    # Each CLI call has its own 12-second deadline. Allow for the full transport matrix on a hosted Mac.
    if target == "x86_64-unknown-linux-gnu":
        subprocess.run([sys.executable, "scripts/test-host-health-record.py", str(extracted / "vapor")], check=True, timeout=60)
    subprocess.run(["python3", "scripts/test-daemon-restart-guard.py", str(extracted / "vapor")], check=True, timeout=120)
    subprocess.run(["python3", "scripts/runtime-sizes.py", "--archive", target, str(extracted)], check=True)
    subprocess.run(["python3", "scripts/test-runtime-footprint.py", str(extracted)], check=True, timeout=90)
    subprocess.run(["python3", "scripts/test-install.py", "scripts/install.sh", str(extracted / "vapord"), str(extracted / "vapor")], check=True, timeout=120)
    assert (extracted / "SOURCE_COMMIT").read_text().strip() == source
    for name in ("vapor", "vapord"):
        version = subprocess.check_output([str(extracted / name), "--version"], text=True, timeout=10).strip()
        assert version == f"{name} {tag[1:]}", version
    assert subprocess.check_output([str(extracted / "vapor"), "trail", "--version"], text=True, timeout=10).strip() == "vapor-trail 0.6.2"
    subprocess.run(["python3", "scripts/test-prompt-history-package.py", str(extracted)], check=True, timeout=50)
    subprocess.run(["python3", "scripts/test-chapter-reader.py", str(extracted)], check=True, timeout=90)
    subprocess.run(["python3", "scripts/test-trail.py", str(extracted)], check=True, timeout=50)
    subprocess.run(["python3", "scripts/test-mission-lifecycle.py", str(extracted)], check=True, timeout=180)
    plugins = root / "plugins"
    plugins.mkdir()
    sock = root / "smoke.sock"
    daemon = subprocess.Popen([
        str(extracted / "vapord"), "--socket", str(sock),
        "--state", str(root / "pool.json"), "--plugins-dir", str(plugins),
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
