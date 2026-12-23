# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Restart the daemon under a running session, once with a kill and once as an update does.

Usage: test-daemon-restart.py <folder with vapor and vapord>
The client in the session is a stand-in. Everything it needs is in a temporary folder.
"""
import contextlib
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
# It repeats every line that it gets, and draws the screen of an idle or a working Codex. A reading
# of its usage gets no answer.
CLIENT = """#!/bin/sh
case "$*" in *app-server*) echo $PPID >> "$HOME/readings"; while read -r _; do :; done; exit ;; esac
stty -echo
screen=idle
say() { echo "$1 from $$."; cat "$HOME/$screen"; }
say started
while IFS= read -r line; do
  case "$line" in
    quit) exit 3 ;;
    ask) vapor ask --no-wait "Which color?" > "$HOME/ask" 2>&1; line="ask $?" ;;
    permit) vapor ask --permission "Write fixture.txt?" > "$HOME/permit" 2>&1; line="permit $?" ;;
    wait) (vapor ask "Which tool?"; echo "exit $?") > "$HOME/wait" 2>&1 & ;;
    list) vapor notification ls --all > "$HOME/list" 2>&1; line="list $?" ;;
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
    (home / "codex/auth.json").write_text('{"tokens": {"account_id": "work"}}')
    (home / "readings").touch()
    env = dict(HOME=str(home), PATH=f"{programs}:{home}/bin:/usr/bin:/bin", TERM="xterm-256color",
               LANG="en_US.UTF-8", DO_NOT_TRACK="1", VAPOR_DISABLE_UPDATES="1",
               VAPOR_DAEMON_URL=f"unix://{address}")
    command = [programs / "vapord", "--state", home / ".config/vapor/pool.json", "--probe-interval-secs", "600"]
    shown = bytearray()
    terminal = wrapper = daemon = own = None

    def send(method, path, body=None):
        """Sends the person's request and returns its connection. Nothing while no daemon runs."""
        data = b"" if body is None else json.dumps(body).encode()
        connection = socket.socket(socket.AF_UNIX)
        connection.settimeout(10)
        try:
            connection.connect(address)
        except (ConnectionRefusedError, FileNotFoundError):
            return connection.close()
        token = home / ".local/share/vapor/local-token"
        token = token.read_text() if token.exists() else ""
        connection.sendall(f"{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n"
                           f"Authorization: Bearer {token}\r\nContent-Type: application/json\r\n"
                           f"Content-Length: {len(data)}\r\n\r\n".encode() + data)
        return connection

    def ask(method, path, body=None):
        connection = send(method, path, body)
        if not connection:
            return None
        with connection:
            answer = b"".join(iter(lambda: connection.recv(65536), b""))
        head, _, body = answer.partition(b"\r\n\r\n")
        assert head.startswith(b"HTTP/1.1 200"), (path, answer)
        return json.loads(body)

    def until(what, found):
        """Waits for something, and reads what the terminal shows meanwhile."""
        end = time.monotonic() + 20
        while not (value := found()):
            assert time.monotonic() < end, (what, bytes(shown[-3000:]), (home / "log").read_text())
            if terminal and select.select([terminal], [], [], 0.02)[0]:
                with contextlib.suppress(OSError):  # Linux refuses once the wrapper is gone.
                    shown.extend(os.read(terminal, 65536))
            elif not terminal:
                time.sleep(0.02)
        return value

    def serve():
        return subprocess.Popen([*command, "--socket", address], env=env, stdin=subprocess.DEVNULL,
                                stdout=log, stderr=log)

    def session():
        sessions = ask("GET", "/v1/tasks")
        assert len(sessions) == 1, sessions
        return sessions[0]

    def says(line, answer=None, meanwhile=None):
        """Types a line into the client, and waits for what it says to that."""
        before = len(shown)
        os.write(terminal, line.encode() + b"\r")
        if meanwhile:
            meanwhile()
        answer = rf"({answer or line}) from {client}\.".encode()
        return until(line, lambda: re.search(answer, shown[before:]))[1].decode()

    def person(*words):
        """Runs a command in a terminal of the person's own."""
        done = subprocess.run([programs / "vapor", *words], env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, timeout=20)
        assert done.returncode == 0, done
        return done.stdout

    def waiting(title):
        open_ones = ask("GET", "/v2/notifications")["notifications"]
        return [one["id"] for one in open_ones if one["title"] == title]

    def decide(title, *answer):
        """Answers what a command waits for, as the person would."""
        [request] = until(title, lambda: waiting(title))
        person("notification", "answer", request, *answer)

    def asked(listed):
        """The questions in a list."""
        return {one["title"] for one in json.loads(listed)["notifications"]}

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

            for end, action, code in ((signal.SIGKILL, "allow_once", 0), (signal.SIGTERM, "reject_once", 6)):
                # A question of the session and one of the person's own terminal wait all the while.
                says("wait")
                own = subprocess.Popen([programs / "vapor", "ask", "Which branch?"], env=env, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
                # So does one of a script whose terminal closes: the shell that began it ends.
                asks = '(vapor ask "Which city?"; echo "exit $?") > "$HOME/script" 2>&1 & read _'
                script = subprocess.Popen(["sh", "-c", asks], env=env, stdin=subprocess.PIPE, start_new_session=True)
                for title in ("Which tool?", "Which branch?", "Which city?"):
                    until(title, lambda: waiting(title))
                script.communicate(timeout=10)
                # Neither a reading nor a request that waits for it keeps an update from going on.
                waits = send("POST", "/v1/probe")
                until("a reading", lambda: str(daemon.pid) in (home / "readings").read_text().split())
                daemon.send_signal(end)
                daemon.wait(10)
                waits.close()
                says("alone")
                daemon = serve()
                until("the next daemon", lambda: ask("GET", "/v1/health"))
                assert known.items() <= session().items(), (known, session())
                assert len(ask("GET", "/v1/snapshot")["leases"]) == 1
                # What the client does reaches the new daemon, and commands in the session work.
                for state in ("working", "idle"):
                    says(state)
                    until(state, lambda: session()["state"] == state)
                assert says("ask", r"ask \d+") == "ask 0", (home / "ask").read_text()
                permit = says("permit", r"permit \d+", lambda: decide("Write fixture.txt?", "--action", action))
                assert permit == f"permit {code}", (home / "permit").read_text()
                # All three get their answers from the next daemon.
                for title in ("Which tool?", "Which branch?", "Which city?"):
                    decide(title, "--reply", f"The answer to {title}")
                for file in (home / "wait", home / "script"):
                    until("the end of the wait", lambda: "exit" in file.read_text())
                for title, got in (("Which tool?", (home / "wait").read_text()),
                                   ("Which city?", (home / "script").read_text()),
                                   ("Which branch?", own.communicate(timeout=20)[0] + f"exit {own.returncode}")):
                    assert f"The answer to {title}" in got and got.rstrip().endswith("exit 0"), (title, got)
                # A session reads what it asked itself, and the person reads everything.
                assert says("list", r"list \d+") == "list 0", (home / "list").read_text()
                its, listed = {"Which color?", "Write fixture.txt?", "Which tool?"}, asked((home / "list").read_text())
                assert its <= listed and "Which branch?" not in listed, listed
                assert its | {"Which branch?"} <= asked(person("notification", "ls", "--all"))

            # The same database never gets a second daemon.
            second = subprocess.run([*command, "--socket", home / "second.sock"], env=env,
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            words = rf"vapord: Vapor \S+ already runs at unix://{address} as process {daemon.pid}\.\n"
            assert second.returncode == 1 and re.fullmatch(words, second.stderr), second

            os.write(terminal, b"quit\r")
            # A Mac doesn't let a program end before its last output is read. A terminal always reads.
            _, status = until("the end of the wrapper", lambda: (gone := os.waitpid(wrapper, os.WNOHANG))[0] and gone)
            wrapper = terminal = None
            assert os.waitstatus_to_exitcode(status) == 3, status
            until("the end of the session", lambda: ask("GET", "/v1/tasks") == [])
        finally:
            if wrapper:
                if terminal:
                    os.close(terminal)  # Or the wait below never ends on a Mac, and hides what failed.
                os.kill(wrapper, signal.SIGKILL)
                os.waitpid(wrapper, 0)
            for left in filter(None, (own, daemon)):
                left.kill()
                left.wait()
print("A session went on through two restarts of its daemon, commands in it, beside it, and of a closed terminal got "
      "the person's answers, the session read only its own questions, and its database had one daemon at a time.")
