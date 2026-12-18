# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise the exact distribution archive from this checkout."""
import argparse
from concurrent.futures import ThreadPoolExecutor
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

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument(
    "--package-only",
    action="store_true",
    help="verify archive layout, ABI, size budgets, versions, and isolated daemon health without repeating consumer E2E suites",
)
parser.add_argument("target")
args = parser.parse_args()

tag = "v" + tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
target = args.target
archive = Path("dist") / f"vapor-{tag}-{target}.tar.gz"
source = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True, timeout=10).strip()


def run_isolated(entry):
    cmd, limit = entry
    env = {**os.environ, "PYTHONUNBUFFERED": "1"}
    try:
        proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=limit, env=env)
        return cmd, proc.returncode, proc.stdout, False
    except subprocess.TimeoutExpired as exc:
        out = exc.stdout.decode(errors="replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        return cmd, 124, out, True
with tempfile.TemporaryDirectory(prefix="vapor-release-") as temporary:
    root = Path(temporary)
    extracted = root / f"vapor-{tag}-{target}"
    with tarfile.open(archive) as package:
        members = package.getmembers()
        expected = {
            f"{extracted.name}/{name}" for name in
            ("vapor", "vapord", "vapor-plugin-host", "vapor-trail-0.6.13", "LICENSE", "README.md", "SOURCE_COMMIT")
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
    if os.environ.get("VAPOR_SIZE_MODE"):
        assert os.environ["VAPOR_BUILD_COMMIT"] == source
    # Surface size deltas before subprocess smoke tests. Keep the original
    # ABI and help checks even when the size check fails.
    sizes = subprocess.run(["python3", "scripts/runtime-sizes.py", "--archive", target, str(extracted)], timeout=30)
    if target == "aarch64-apple-darwin":
        subprocess.run([
            sys.executable, "scripts/check-apple-sqlite-abi.py", target,
            extracted / "vapor", extracted / "vapor-plugin-host",
            "--system-helper", extracted / "vapor-trail-0.6.13",
        ], check=True, timeout=45)
    executables = [str(extracted / name) for name in ("vapor", "vapor-plugin-host", "vapor-trail-0.6.13")]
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
    sizes.check_returncode()
    assert (extracted / "SOURCE_COMMIT").read_text().strip() == source
    for name in ("vapor", "vapord"):
        version = subprocess.check_output([str(extracted / name), "--version"], text=True, timeout=10).strip()
        assert version == f"{name} {tag[1:]}", version
    assert subprocess.check_output([str(extracted / "vapor"), "trail", "--version"], text=True, timeout=10).strip() == "vapor-trail 0.6.13"
    if not args.package_only:
        # Measure process footprint before starting concurrent daemon fixtures.
        subprocess.run(["python3", "scripts/test-runtime-footprint.py", str(extracted)], check=True, timeout=90)
        # Each CLI call has its own 12-second deadline. Each suite uses an isolated
        # TemporaryDirectory and private socket or ephemeral loopback port.
        suites = []
        if target == "x86_64-unknown-linux-gnu":
            suites.append(([sys.executable, "scripts/test-host-health-record.py", str(extracted / "vapor")], 60))
        suites.extend([
            (["python3", "scripts/test-daemon-restart-guard.py", str(extracted / "vapor")], 120),
            (["python3", "scripts/test-install.py", "scripts/install.sh", str(extracted / "vapord"), str(extracted / "vapor")], 120),
            (["python3", "scripts/test-prompt-history-package.py", str(extracted)], 50),
            (["python3", "scripts/test-session-approval.py", str(extracted), "--paired-input-only"], 35),
            (["python3", "scripts/test-chapter-reader.py", str(extracted)], 90),
            (["python3", "scripts/test-trail.py", str(extracted)], 50),
            (["python3", "scripts/test-mission-lifecycle.py", str(extracted)], 180),
        ])
        workers = min(4, len(suites), os.cpu_count() or 2)
        with ThreadPoolExecutor(max_workers=workers) as pool:
            results = list(pool.map(run_isolated, suites))
        failed = []
        for cmd, code, out, timed_out in results:
            if out:
                sys.stdout.write(out)
                if not out.endswith("\n"):
                    sys.stdout.write("\n")
            if timed_out:
                sys.stderr.write(f"TIMED OUT: {' '.join(cmd)}\n")
                failed.append((cmd, code))
            elif code != 0:
                sys.stderr.write(f"FAILED (exit {code}): {' '.join(cmd)}\n")
                failed.append((cmd, code))
        sys.stdout.flush()
        sys.stderr.flush()
        if failed:
            cmd, code = failed[0]
            raise subprocess.CalledProcessError(code, cmd)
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
