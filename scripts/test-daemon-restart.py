# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Restart the daemon under a running session, once as an update does and once with a kill.

Usage: test-daemon-restart.py <folder with vapor and vapord>
The client in the session is a stand-in. Everything it needs is in a temporary folder.
"""
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import socket
import subprocess
import sys
import tempfile
import time

programs = Path(sys.argv[1]).resolve(strict=True)
IDLE = ("\x1b[2J\x1b[H• Done.\r\n\r\n› Ask Codex to do anything\r\n\r\n"
        "  GPT-6.2-Astra high · ~/work\r\n  ← for agents · ? for shortcuts")
# It repeats every line that it gets, and draws the screen of an idle or a working Codex.
CLIENT = """#!/bin/sh
stty -echo
screen=idle
say() { echo "$1 from $$."; cat "$HOME/$screen"; }
say started
while IFS= read -r line; do
  case "$line" in
    quit) exit 3 ;;
    ask) vapor ask --no-wait "Which color?" > "$HOME/ask" 2>&1; line="ask $?" ;;
    idle|working) screen=$line ;;
  esac
  say "$line"
done
"""

# The commands in a session get their access through a socket under this folder, and on a Mac the
# path of a socket has room for 103 characters. A longer name here would leave them without it.
with tempfile.TemporaryDirectory(prefix="vapor-", dir="/tmp") as temporary:
    home = Path(temporary).resolve()
    address = str(home / "d.sock")
    for folder in ("bin", "codex", "work"):
        (home / folder).mkdir()
    (home / "idle").write_text(IDLE)
    (home / "working").write_text(IDLE.replace("Done.", "Working (12s • esc to interrupt)"))
    (home / "bin/codex").write_text(CLIENT)
    (home / "bin/codex").chmod(0o755)
    env = dict(HOME=str(home), PATH=f"{programs}:{home}/bin:/usr/bin:/bin", TERM="xterm-256color",
               LANG="en_US.UTF-8", DO_NOT_TRACK="1", VAPOR_DISABLE_UPDATES="1",
               VAPOR_DAEMON_URL=f"unix://{address}")
    shown = bytearray()
    terminal = wrapper = daemon = None

    def ask(method, path, body=None):
        """What the daemon answers. Nothing while none runs."""
        data = b"" if body is None else json.dumps(body).encode()
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(10)
            try:
                client.connect(address)
            except (ConnectionRefusedError, FileNotFoundError):
                return None
            client.sendall(f"{method} {path} HTTP/1.1\r\nHost: vapor\r\nConnection: close\r\n"
                           f"Content-Type: application/json\r\nContent-Length: {len(data)}\r\n\r\n".encode() + data)
            answer = b"".join(iter(lambda: client.recv(65536), b""))
        head, _, body = answer.partition(b"\r\n\r\n")
        assert head.startswith(b"HTTP/1.1 200"), (path, answer)
        return json.loads(body)

    def until(what, found):
        """Waits for something, and reads what the terminal shows meanwhile."""
        end = time.monotonic() + 20
        while not (value := found()):
            assert time.monotonic() < end, (what, bytes(shown[-3000:]), (home / "log").read_text())
            if terminal and select.select([terminal], [], [], 0.02)[0]:
                shown.extend(os.read(terminal, 65536))
            elif not terminal:
                time.sleep(0.02)
        return value

    def serve(socket_path=address):
        return subprocess.Popen(
            [programs / "vapord", "--socket", socket_path, "--state", home / ".config/vapor/pool.json",
             "--probe-interval-secs", "0"], env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log)

    def session():
        sessions = ask("GET", "/v1/tasks")
        assert len(sessions) == 1, sessions
        return sessions[0]

    def says(line, answer=None):
        """Types a line into the client, and waits for what it says to that."""
        before = len(shown)
        os.write(terminal, line.encode() + b"\r")
        answer = rf"({answer or line}) from {client}\.".encode()
        return until(line, lambda: re.search(answer, shown[before:]))[1].decode()

    with open(home / "log", "w") as log:
        try:
            daemon = serve()
            until("a daemon", lambda: ask("GET", "/v1/health"))
            ask("POST", "/v1/accounts", dict(
                id="codex:work", label="Work", provider="codex", config_dir=str(home / "codex"), readiness="ready",
                active_sessions=0, active_frontier_sessions=0, supports_images=True))
            wrapper, terminal = pty.fork()
            if wrapper == 0:
                os.chdir(home / "work")
                os.execve(programs / "vapor", ["vapor", "codex", "--no-primer", "--approvals", "off"], env)
            client = until("a client", lambda: re.search(rb"started from (\d+)\.", shown))[1].decode()
            until("an idle session", lambda: session()["state"] == "idle")
            known = {key: session()[key] for key in ("id", "session_id", "pid", "account_id")}
            assert known["pid"] == wrapper, known

            for end in (signal.SIGTERM, signal.SIGKILL):
                daemon.send_signal(end)
                daemon.wait(20)
                says("alone")
                daemon = serve()
                until("the next daemon", lambda: ask("GET", "/v1/health"))
                assert known.items() <= session().items(), (known, session())
                assert len(ask("GET", "/v1/snapshot")["leases"]) == 1
                # What the client does reaches the new daemon, and commands in the session work.
                for state in ("working", "idle"):
                    says(state)
                    until(state, lambda: session()["state"] == state)
                until("access", lambda: says("ask", r"ask \d+") == "ask 0")

            # The same database never gets a second daemon.
            second = subprocess.run(
                [programs / "vapord", "--socket", home / "second.sock", "--state", home / ".config/vapor/pool.json"],
                env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            words = rf"vapord: Vapor \S+ already runs at unix://{address} as process {daemon.pid}\.\n"
            assert second.returncode == 1 and re.fullmatch(words, second.stderr), second

            os.write(terminal, b"quit\r")
            _, status = os.waitpid(wrapper, 0)
            wrapper = None
            assert os.waitstatus_to_exitcode(status) == 3, status
            until("the end of the session", lambda: ask("GET", "/v1/tasks") == [])
        finally:
            if wrapper:
                os.kill(wrapper, signal.SIGKILL)
                os.waitpid(wrapper, 0)
            if daemon:
                daemon.kill()
                daemon.wait()
print("A session went on through two restarts of its daemon, and its database had one daemon at a time.")
