#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Exercise a packaged CLI and daemon with a private, disposable file library."""
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import time


def exercise(directory):
    directory = Path(directory).resolve()
    with tempfile.TemporaryDirectory(prefix="vf-") as tmp:
        root = Path(tmp).resolve()
        sock = root / "d.sock"
        env = {
            "HOME": str(root),
            "PATH": os.defpath,
            "VAPOR_DAEMON_URL": "unix://" + str(sock),
            "VAPOR_AUTH_TOKEN": "disposable-file-test",
        }
        args = [directory / "vapord", "--socket", sock, "--state", root / "pool.json",
                "--probe-interval-secs", "0", "--auth-token", env["VAPOR_AUTH_TOKEN"]]

        def cli(*args, success=True, extra=None):
            p = subprocess.run([directory / "vapor", "files", *args], env={**env, **(extra or {})},
                               stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
            assert (p.returncode == 0) == success, (args[0], p.returncode, p.stderr.decode())
            return p.stdout

        def start(extra=None):
            process = subprocess.Popen(args, env={**env, **(extra or {})}, cwd=root, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                until = time.monotonic() + 10
                while time.monotonic() < until and process.poll() is None:
                    if sock.is_socket():
                        return process
                    time.sleep(0.02)
                raise AssertionError("file fixture daemon did not start")
            except BaseException:
                stop(process)
                raise

        def stop(process, status=0):
            if process.poll() is None:
                process.terminate()
            assert process.wait(timeout=10) == status

        daemon = start()
        try:
            source = root / "minutes & totals.md"
            original = b"Meeting minutes\n" + bytes(range(32, 127)) * 15
            source.write_bytes(original)
            ident = cli("add", source).decode().strip()
            assert ident.startswith("f_") and len(ident) == 28
            assert cli("add", source).decode().strip() == ident
            assert cli("ls", "--kind", "markdown").decode().splitlines() == [
                f"{ident}\tmarkdown\t{len(original)}\t{source.name}"]
            link = root / "link"
            link.symlink_to(source)
            cli("add", link, success=False)
            cli("add", root, success=False)
            cli("status", success=False, extra={"VAPOR_SESSION_ID": "missing-session-token"})
            source.write_bytes(b"changed source")
            assert cli("cat", ident) == original
            stored = Path(cli("path", ident).decode().strip())
            assert stored.read_bytes() == original and stored.suffix == ".md"
            cli("pin", ident)
            cli("rm", ident, success=False)
            cli("unpin", ident)
            cli("rm", ident)
            assert cli("ls") == b"" and ident in cli("trash").decode()
            out = root / "exports"
            out.mkdir()
            keep = out / "index.json"
            keep.write_text("existing file")
            exported = Path(cli("export", "--to", out).decode().strip())
            assert exported.parent == out and keep.read_text() == "existing file"
            rows = json.loads((exported / "index.json").read_text())["files"]
            assert len(rows) == 1
            entry = rows[0]
            assert entry["file"]["id"] == ident and entry["file"]["trash"] is not None
            assert entry["file"]["sha256"] == hashlib.sha256(original).hexdigest()
            assert (exported / entry["path"]).read_bytes() == original
            for p in [exported, *exported.rglob("*")]:
                assert stat.S_IMODE(p.stat().st_mode) & 0o077 == 0, p.name
            cli("restore", ident)
            stop(daemon)
            daemon = start()
            assert cli("cat", ident) == original and cli("trash") == b""
            assert json.loads(cli("status"))
        finally:
            stop(daemon)
        # A stop signal ends a unit's main process with the status its service restarts
        # on. A daemon that only inherited the unit's environment ends with success.
        unit = {"VAPOR_SUPERVISOR": "systemd"}
        stop(start(unit), 75)
        stop(start({**unit, "SYSTEMD_EXEC_PID": "1"}))
    print("Packaged file commands passed import, identity, permissions, trash, export, restart, and stop status.")


if __name__ == "__main__":
    exercise(sys.argv[1])
