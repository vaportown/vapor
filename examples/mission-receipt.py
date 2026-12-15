# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Replay one Mission request on a disposable macOS or Linux host.

Run from the repository root with python3 examples/mission-receipt.py target/debug.
Only this example's temporary store survives the daemon restart. No agent starts.
"""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time


@contextmanager
def host(binaries, home, name):
    # Use a different socket on restart and keep the same database.
    sock = home / f"{name}.sock"
    env = {
        "HOME": str(home),
        "PATH": os.defpath,
        "TMPDIR": str(home),
        "DO_NOT_TRACK": "1",
        "VAPOR_DAEMON_URL": f"unix://{sock}",
        "VAPOR_KERNEL": "on",
    }
    args = [
        binaries / "vapord", "--listen", "127.0.0.1:0", "--socket", sock,
        "--state", home / ".local/share/vapor/pool.json", "--plugins-dir", home / "plugins",
        "--probe-interval-secs", "0",
    ]
    process = subprocess.Popen(args, cwd=home, env=env, stdin=subprocess.DEVNULL,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def mission(*words, body=None, conflict=False, timeout=30):
        result = subprocess.run(
            [binaries / "vapor", "mission", *words], cwd=home, env=env, timeout=timeout,
            input=json.dumps(body) if body is not None else "", text=True, capture_output=True,
        )
        if conflict:
            if result.returncode == 0 or "HTTP 409" not in result.stderr:
                raise RuntimeError("Expected HTTP 409 for a request ID with different arguments")
            return
        if result.returncode:
            raise RuntimeError(result.stderr.strip())
        return json.loads(result.stdout)

    try:
        deadline = time.monotonic() + 20
        # The socket can exist before the host serves requests. Retry only a read.
        last_error = None
        while process.poll() is None and time.monotonic() < deadline:
            if sock.is_socket():
                try:
                    mission("list", "--json", timeout=2)
                    break
                except (RuntimeError, subprocess.TimeoutExpired) as error:
                    last_error = error
            time.sleep(0.05)
        else:
            raise RuntimeError("The temporary host did not answer vapor mission list") from last_error
        yield mission
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def exercise(binaries, home):
    start = {"request_id": "guide-check", "kept": True}
    change = {"request_id": "choose-preset", "command": "state.set@1",
              "args": {"path": "/preset", "value": "Lantern"}}
    with host(binaries, home, "first") as mission:
        created = mission("start", "--json-stdin", body=start)
        mid = created["mission"]
        create_receipt = mission("request", "root", start["request_id"])
        command = ("command", mid, "--json-stdin")
        lookup = ("request", mid, change["request_id"])
        first = mission(*command, body=change)
        print("Admission", first["state"])
        deadline = time.monotonic() + 20
        while True:
            receipt = mission(*lookup)
            effect = receipt.get("effect")
            if effect and effect["state"] == "ok":
                break
            if time.monotonic() > deadline or (effect and effect["state"] in ("failed", "unknown")):
                raise RuntimeError(f"Expected a completed state change, got {receipt}")
            time.sleep(0.1)
        print("Receipt", receipt["entry"], effect["key"], effect["state"])

    with host(binaries, home, "second") as mission:
        if (mission("start", "--json-stdin", body=start) != created
                or mission("request", "root", start["request_id"]) != create_receipt):
            raise RuntimeError("The creation receipt changed across restart")
        if mission(*command, body=change) != first:
            raise RuntimeError("Replaying the command changed the admission")
        print("Replay", first["state"])
        different = {**change, "args": {"path": "/preset", "value": "Felt"}}
        mission(*command, body=different, conflict=True)
        if mission(*lookup) != receipt:
            raise RuntimeError("The original receipt changed")
        print("Changed arguments rejected with HTTP 409")
        print("Original receipt unchanged")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path, help="Directory containing vapor and vapord")
    binaries = parser.parse_args().bin_dir.resolve()
    # Short names keep Unix socket paths within the macOS length limit.
    with tempfile.TemporaryDirectory(prefix="vapor-example-", dir="/tmp") as directory:
        home = Path(directory).resolve()
        (home / "plugins").mkdir()
        exercise(binaries, home)
