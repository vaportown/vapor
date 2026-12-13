# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run account discovery, qualification, and dispatch against a synthetic profile manager."""
import json
import os
import pty
import runpy
import select
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def launch_codex(binary, home, env):
    pid, terminal = pty.fork()
    if pid == 0:
        os.chdir(home)
        os.execve(binary, [str(binary), "codex", "--model", "fixture"], env)

    output = b""
    try:
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if not select.select([terminal], [], [], 0.25)[0]:
                continue
            try:
                chunk = os.read(terminal, 8192)
            except OSError:
                break
            if not chunk:
                break
            output = (output + chunk)[-30000:]
            # The fixture writes its marker from the native client. The
            # manager must then reap it, release custody, and exit. Closing
            # the terminal at the marker sends SIGHUP during that cleanup.
        else:
            raise RuntimeError("Synthetic terminal did not reach EOF")
        assert b"BOUND-PTY-OK" in output, repr(output[-1000:])
    finally:
        os.close(terminal)
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                assert os.waitstatus_to_exitcode(status) == 0, "Managed launch did not exit successfully"
                break
            time.sleep(0.05)
        else:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
            raise RuntimeError("Synthetic terminal failed to exit")


def verify(bins, home, fixture):
    fixture["setup"](home)
    # Current installations only have the OH authority. Exercise the Rust
    # discovery guard and the manager's path choice through the public CLI.
    canonical = home / ".config/oh/config.json"
    canonical.parent.mkdir()
    (home / ".config/diocles/config.json").rename(canonical)
    (home / ".local/bin/diocles").rename(home / ".local/bin/oh")
    plugins = home / "plugins"
    plugins.mkdir()
    sock = home / "v.sock"
    env = dict(
        HOME=str(home),
        PATH=os.defpath + ":/opt/homebrew/bin:/usr/local/bin",
        USER="test",
        TERM="xterm-256color",
        VAPOR_DAEMON_URL="unix://" + str(sock),
    )

    def cli(*args, cwd=home):
        return subprocess.check_output(
            [bins / "vapor", *args], env=env, cwd=cwd, text=True, timeout=35
        )

    daemon = subprocess.Popen(
        [bins / "vapord", "--listen", "127.0.0.1:0", "--socket", sock,
         "--state", home / "pool.json", "--plugins-dir", plugins, "--probe-interval-secs", "0"],
        cwd=home, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        deadline = time.monotonic() + 8
        while not sock.exists():
            assert daemon.poll() is None and time.monotonic() < deadline, "Daemon socket unavailable"
            time.sleep(0.05)
        (home / "expired").touch()
        # The retired `pool` form and the `harness` form run the same command.
        first = cli("pool", "import")
        assert "harness qualify codex:managed:" in first and "another machine" in first, first
        cli("pool", "qualify", "codex:managed:" + fixture["KEY"])
        # A qualified profile can also have a live interactive session.
        (home / "live").touch()
        second = cli("harness", "import")
        assert "Already in the pool" in second and "another machine" in second, second
        project = home / "src" / "studio"
        (project / ".git").mkdir(parents=True)
        routes = json.loads(cli("routing", "preview", "complex", cwd=project))["routes"]
        assert routes[0]["account_id"] == "codex:managed:" + fixture["KEY"], routes
        assert (routes[0]["model"], routes[0]["effort"]) == ("gpt-13-astra", "ultra"), routes
        assert fixture["FOREIGN"] not in json.dumps(routes) and "gpt-99-astra" not in json.dumps(routes)
        launch_codex(bins / "vapor", home, env)
        assert not (home / "record").exists(), "Managed session did not close"
        print("Verified discovery, qualification, repeated sync, managed PTY launch, and release.")
    finally:
        daemon.terminate()
        try:
            daemon.wait(timeout=10)
        except subprocess.TimeoutExpired:
            daemon.kill()
            daemon.wait()
            raise


if __name__ == "__main__":
    script = Path(__file__).resolve()
    binaries = (Path(sys.argv[1]) if len(sys.argv) > 1 else script.parents[1] / "target/debug").resolve()
    authority = runpy.run_path(str(script.with_name("test-managed-codex.py")))
    with tempfile.TemporaryDirectory(prefix="vapor-onb-") as directory:
        verify(binaries, Path(directory), authority)
