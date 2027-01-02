# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Restart the daemon under a running session, once with a kill and once as an update does.

Usage: test-daemon-restart.py <folder with vapor and vapord>
The client in the session is a stand-in. Everything it needs is in a temporary folder.
"""
import contextlib
import fcntl
import json
import http.client
import os
from pathlib import Path
import pty
import re
import select
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time

programs = Path(sys.argv[1]).resolve(strict=True)
contract = Path(__file__).resolve().parents[1] / "crates/vapor-proto/src/home.rs"
FORMAT = int(re.search(r"\bFORMAT: u32 = (\d+);", contract.read_text())[1])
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
    reveal)
      stty raw -echo
      cat "$HOME/announced"
      dd bs=1 count=6 of="$HOME/show" 2>/dev/null
      stty -raw -echo
      screen=last ;;
    private|localedit|remaining) screen=$line ;;
    clipped)
      stty raw -echo
      small=$(stty size)
      cat "$HOME/collapsed"
      dd bs=1 count=6 of="$HOME/reveal" 2>/dev/null
      cat "$HOME/fragment"
      while [ "$(stty size)" = "$small" ]; do sleep 0.02; done
      cat "$HOME/search"
      dd bs=1 count=1 of="$HOME/cancel" 2>/dev/null
      cat "$HOME/draft"
      dd bs=1 count=3 of="$HOME/up" 2>/dev/null
      cat "$HOME/pointed"
      dd bs=1 count=1 of="$HOME/answered" 2>/dev/null
      cat "$HOME/idle"
      while [ "$(stty size)" != "$small" ]; do sleep 0.02; done
      stty -raw -echo
      screen=idle ;;
    queued)
      stty raw -echo
      cat "$HOME/pair"
      dd bs=1 count=1 of="$HOME/pick" 2>/dev/null
      cat "$HOME/last"
      dd bs=1 count=17 of="$HOME/final_paste" 2>/dev/null
      cat "$HOME/last_echo"
      dd bs=1 count=1 of="$HOME/final_enter" 2>/dev/null
      stty -raw -echo
      screen=idle ;;
    writein)
      stty raw -echo
      cat "$HOME/text"
      dd bs=1 count=17 of="$HOME/paste" 2>/dev/null
      cat "$HOME/echo"
      dd bs=1 count=1 of="$HOME/confirm" 2>/dev/null
      stty -raw -echo
      screen=idle ;;
    editdraft|picknamed)
      stty raw -echo
      small=$(stty size)
      if [ "$line" = editdraft ]; then
        cat "$HOME/wrapped"
        while [ "$(stty size)" = "$small" ]; do sleep 0.02; done
      fi
      cat "$HOME/own"
      if [ "$line" = editdraft ]; then
        # Editing in Home can take longer than a temporary resize.
        # Return to the pane, then verify the whole line again on submit.
        while [ "$(stty size)" != "$small" ]; do sleep 0.02; done
        printf '\\033[1;1HWorking (7s)\\033[8;18H'
        while [ ! -e "$HOME/refresh" ]; do sleep 0.02; done
        printf '\\033[2J\\033[1;1H'
        while [ ! -e "$HOME/redraw" ]; do sleep 0.02; done
        cat "$HOME/wrapped"
        while [ "$(stty size)" = "$small" ]; do sleep 0.02; done
        cat "$HOME/own"
        dd bs=1 count=1 of="$HOME/erase" 2>/dev/null
        cat "$HOME/empty"
        dd bs=1 count=23 of="$HOME/revised" 2>/dev/null
        cat "$HOME/edited"
      else
        dd bs=1 count=3 of="$HOME/named" 2>/dev/null
        cat "$HOME/selected"
      fi
      dd bs=1 count=1 of="$HOME/$line-enter" 2>/dev/null
      if [ "$line" = editdraft ]; then
        # [queue.changed] Show the next question at the size of the
        # person's pane, even if the next question also waits for input.
        cat "$HOME/last"
        while [ "$(stty size)" != "$small" ]; do sleep 0.02; done
        cat "$HOME/last"
        dd bs=1 count=1 of="$HOME/local" 2>/dev/null
      fi
      stty -raw -echo
      screen=idle ;;
    replace) screen=first ;;
    change) screen=replacement ;;
    lost)
      stty raw -echo
      cat "$HOME/first"
      dd bs=1 count=1 of="$HOME/once" 2>/dev/null
      cat "$HOME/settle" >/dev/null
      stty -raw -echo
      screen=idle ;;
    question)
      stty raw -echo
      cat "$HOME/first"
      dd bs=1 count=3 of="$HOME/arrow" 2>/dev/null
      cat "$HOME/second"
      dd bs=1 count=1 of="$HOME/enter" 2>/dev/null
      stty -raw -echo
      screen=idle ;;
    native)
      echo '{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Which target?","options":[{"label":"Desktop"},{"label":"Phone"}]}]}}' |
        vapor approve-hook --provider claude --question > "$HOME/received"
      ;;
    agy)
      echo '{"hookEventName":"PreToolUse","toolCall":{"name":"ask_question","args":{"questions":[{"question":"Which targets?","options":["Phone","Desktop"],"is_multi_select":true}]}}}' |
        vapor approve-hook --provider antigravity --question > "$HOME/feedback"
      ;;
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
    question = ("\x1b[2J\x1b[H  Question 1/1 (1 unanswered)\r\n  Which target?\r\n\r\n"
                "  › 1. Desktop\r\n    2. Phone\r\n\r\n"
                "  tab to add notes | enter to submit answer | esc to interrupt")
    text = ("\x1b[?2004h\x1b[2J\x1b[H  Question 1/1 (1 unanswered)\r\n  Which name?\r\n"
            "  › Type your answer (optional)\r\n  enter to submit answer | esc to interrupt")
    queued = "\x1b[?2004h\x1b[2J\x1b[H• Queued follow-up inputs\r\n\r\n"
    submit = "  enter submit   ⌃] skip   ⇧→ main prompt"
    (home / "collapsed").write_text(
        "\x1b[2J\x1b[H• Working (4s · esc to interrupt)\r\n• Queued follow-up inputs\r\n"
        "  ? 1 question\r\n    ⇧← to answer\r\n\r\n› Ask Codex to do anything\r\n\r\n"
        "  GPT-6.3-Astra persistent · ~")
    (home / "announced").write_text(
        "\x1b[2J\x1b[H? Which name?\r\n\r\n• Working (11s • esc to interrupt)\r\n\r\n"
        "• Queued follow-up inputs\r\n  ? 1 question · 19s\r\n    ⇧← to answer\r\n\r\n"
        "› Ask Codex to do anything\r\n\r\n  GPT-6.3 Astra persistent · ~/demo\r\n"
        "  ← for agents    Persistent (11s) | ⚠ 1 · f2")
    (home / "fragment").write_text("\x1b[2J\x1b[H  Which device should show the first")
    prompt = queued + "  Which device should show the first frame?\r\n\r\n"
    draft = prompt + "    1. Phone\r\n  › 2. private"
    (home / "search").write_text(draft + "\r\n       reverse-i-search: p  enter accept · esc cancel\r\n\r\n" + submit)
    (home / "draft").write_text(draft + "\r\n\r\n" + submit)
    (home / "pointed").write_text(prompt + "  › 1. Phone\r\n    2. private\r\n\r\n" + submit)
    write_in = (prompt.replace(queued, queued + "  1 of 2\r\n")
                + "    1. Phone\r\n    2. Desktop\r\n  \x1b[1m› 3. \x1b[mNorth wind\r\n\r\n"
                + submit.replace("enter", "\x1b[1menter\x1b[m") + "   ⇧← next question")
    (home / "wrapped").write_text(write_in.replace("North wind", "North\r\n       wind") + "\x1b[9;12H")
    (home / "own").write_text(write_in + "\x1b[8;18H")
    (home / "empty").write_text(write_in.replace("North wind", "\x1b[2mOther\x1b[m") + "\x1b[8;8H")
    (home / "edited").write_text(write_in.replace("North wind", "South  wind") + "\x1b[8;19H")
    (home / "selected").write_text(write_in.replace("    2.", "  \x1b[1m› 2.\x1b[m")
                                   .replace("  \x1b[1m› 3. \x1b[m", "    3. "))
    (home / "pair").write_text(queued + "  1 of 2\r\n  Which target?\r\n\r\n  › 1. Desktop\r\n"
                               "    2. Phone\r\n    3. Other\r\n\r\n" + submit + "   ⇧← next question")
    last = queued + "  Which name?\r\n\r\n  Type your answer\r\n\r\n" + submit
    (home / "last").write_text(last.replace("Type your answer", "\x1b[2mType your answer\x1b[22m"))
    (home / "private").write_text(last.replace("Type your answer", "private note\r\n\r\n  Type your answer\r\n")
                                + "\x1b[8;3H")
    (home / "localedit").write_text(queued + "  1 of 2\r\n  Which name?\r\n\r\n"
                                  "  \x1b[2mType your answer\x1b[22m\r\n\r\n" + submit + "   ⇧← next question")
    (home / "remaining").write_text(queued + "  Which target?\r\n\r\n  \x1b[1m› 1. Desktop\x1b[22m\r\n"
                                   "    2. Phone\r\n    3. Other\r\n\r\n" + submit)
    (home / "last_echo").write_text(last.replace("Type your answer", "Alpha"))
    (home / "text").write_text(text)
    (home / "echo").write_text(text.replace("Type your answer (optional)", "Alpha"))
    (home / "replacement").write_text(question.replace("Which target?", "Which format?").replace(
        "Desktop", "PDF").replace("Phone", "HTML"))
    (home / "first").write_text(question)
    os.mkfifo(home / "settle")
    (home / "second").write_text(question.replace("› 1.", "  1.").replace("  2.", "› 2."))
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

    def question_item():
        with send("GET", f"/v1/home/feed?format={FORMAT}") as connection:
            response = http.client.HTTPResponse(connection)
            response.begin()
            assert response.status == 200
            needs = json.loads(response.readline())["all"]["needs"]
            return next((n for n in needs if n["seen"].startswith("question-")), None)

    def open_question():
        # [queue.first] Start Home in a second terminal. No input should
        # be necessary to show the editor, and Home must not answer it.
        reader, screen = pty.fork()
        if reader == 0:
            os.chdir(home / "work")
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 80, 0, 0))
            os.execve(programs / "vapor", ["vapor", "--here"], env)

        def editor():
            if select.select([screen], [], [], 0)[0]:
                assert os.read(screen, 65536), "Home exited before the editor opened"
            n = question_item()
            return n and n["reply"]["with"] == "text" and "Which name?" in n["text"] and n

        try:
            return until("revealed editor", editor)
        finally:
            os.close(screen)
            with contextlib.suppress(ProcessLookupError):
                os.kill(reader, signal.SIGTERM)
            os.waitpid(reader, 0)

    def back_at_prompt(command):
        # [queue.changed] Losing a poll can withdraw the choices while the
        # child is in raw mode. Its reply follows stty restoring line input.
        marker = f"{command} from {client}.".encode()
        until(f"line input after {command}", lambda: marker in shown
              and not question_item() and session()["state"] == "idle")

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

            os.write(terminal, b"native\r")
            native = until("the native question", question_item)
            assert native["text"] == "Which target?"
            select_phone = dict(do="answer", need=native["id"], seen=native["seen"], given=dict(one="1"))
            assert ask("POST", "/v1/home/act", select_phone)["result"] == "done"
            got = json.loads(until("the tool answer", lambda: (home / "received").read_bytes()))
            assert got["hookSpecificOutput"]["updatedInput"]["answers"] == {"Which target?": "Phone"}
            assert ask("POST", "/v1/home/act", select_phone)["result"] == "refused"
            until("the hook retired", lambda: not question_item())

            os.write(terminal, b"agy\r")
            multiple = until("an Antigravity question", question_item)
            assert multiple["text"] == "Which targets?"
            both = dict(do="answer", need=multiple["id"], seen=multiple["seen"], given=dict(several=["0", "1"]))
            assert ask("POST", "/v1/home/act", both)["result"] == "done"
            feedback = json.loads(until("the tool feedback", lambda: (home / "feedback").read_bytes()))
            assert feedback["decision"] == "deny"
            assert feedback["reason"].endswith('{"Which targets?":["Phone","Desktop"]}')
            until("the second hook retired", lambda: not question_item())

            says("replace")
            old = until("first question", question_item)
            says("change")
            new = until("replaced question", lambda: (n := question_item()) and "Which format?" in n["text"] and n)
            assert old["seen"] != new["seen"]
            stale = dict(do="answer", need=old["id"], seen=old["seen"], given=dict(one="pick-2"))
            assert ask("POST", "/v1/home/act", stale)["result"] == "refused"
            says("idle")
            until("no old form", lambda: not question_item())

            os.write(terminal, b"writein\r")
            field = until("a text question", question_item)
            reply = dict(do="answer", need=field["id"], seen=field["seen"], given=dict(text="Alpha"))
            assert ask("POST", "/v1/home/act", reply)["result"] == "done"
            assert (home / "paste").read_bytes() == b"\x1b[200~Alpha\x1b[201~"
            assert (home / "confirm").read_bytes() == b"\r"
            back_at_prompt("writein")

            # [queue.first] The title is visible before the editor opens.
            # The only action on the queue is to open it.
            os.write(terminal, b"reveal\r")
            hidden = until("the queue", question_item)
            assert hidden["text"] == "Which name?", hidden
            early = dict(do="answer", need=hidden["id"], seen=hidden["seen"], given=dict(text="Alpha"))
            assert ask("POST", "/v1/home/act", early)["result"] == "refused"
            # [queue.changed] A reveal and the new form can share a
            # delivery. A local paste must retire that form immediately.
            offered = open_question()
            assert offered["seen"] != hidden["seen"]
            assert (home / "show").read_bytes() == b"\x1b[1;2D"
            says("private")
            until("the local draft", lambda: b"private note" in shown)

            def retired():
                current = question_item()
                assert "private note" not in str(current), current
                return current is None

            until("withdrawal after reveal", retired)
            stale = dict(do="answer", need=offered["id"], seen=offered["seen"], given=dict(text="Alpha"))
            assert ask("POST", "/v1/home/act", stale)["result"] == "refused"
            says("idle")

            # [queue.changed] A local Enter can move from a text field
            # to choices without showing the main prompt in between.
            says("localedit")
            field = until("first text question", question_item)
            assert "1 of 2" in field["text"] and field["reply"]["with"] == "text", field
            says("remaining")
            last = until("choices after local input", lambda: (n := question_item())
                         and "Which target?" in n["text"] and n)
            assert [a["label"] for a in last["reply"]["answers"]][:2] == ["Desktop", "Phone"], last
            says("idle")
            until("the local queue closed", lambda: not question_item())

            # [queue.unsure] [queue.changed] A heading can scroll off
            # during reveal. The resize sends no key, and the new form
            # needs a new choice even when the item ID stays the same.
            os.write(terminal, b"clipped\r")
            old_pick = None
            for action in ["Show question", "Expand question", "Close history search",
                           "Back to choices", "Choose option 1"]:
                item = until(action, lambda: (q := question_item()) and
                             any(a["label"] == action for a in q["reply"].get("answers", [])) and q)
                assert "private" not in str(item) and "reverse-i-search" not in str(item)
                if old_pick:
                    assert ask("POST", "/v1/home/act", old_pick)["result"] == "refused"
                choice = next(a["id"] for a in item["reply"]["answers"] if a["label"] == action)
                # [queue.next] Only the final option submits an answer.
                if action == "Show question":
                    assert item["seen"].startswith("question-queued-")
                elif action == "Choose option 1":
                    assert item["seen"].startswith("question-menu-1-")
                else:
                    assert item["seen"].startswith("question-menu-0-")
                old_pick = dict(do="answer", need=item["id"], seen=item["seen"], given=dict(one=choice))
                assert ask("POST", "/v1/home/act", old_pick)["result"] == "done", action
            for step, expected in [("reveal", b"\x1b[1;2D"), ("cancel", b"\x1b"),
                                   ("up", b"\x1b[A"), ("answered", b"\r")]:
                assert (home / step).read_bytes() == expected, step
            back_at_prompt("clipped")

            # [queue.first] [queue.person-answers] Only the screen that asks
            # for the draft gets it. Reading it sends no key to the client.
            os.write(terminal, b"editdraft\r")
            narrow = until("a wrapped answer", question_item)
            assert "North" not in str(narrow) and "wind" not in str(narrow)
            assert [a["label"] for a in narrow["reply"]["answers"]] == ["Phone", "Desktop", "Expand question"]
            assert narrow["seen"].startswith("question-menu-2-")
            expand = dict(do="answer", need=narrow["id"], seen=narrow["seen"], given=dict(one="pick-3"))
            assert ask("POST", "/v1/home/act", expand)["result"] == "done"
            unfinished = until("an unfinished answer", lambda: (n := question_item()) and
                               n["seen"] != narrow["seen"] and n["reply"].get("answers") and n)
            assert "North" not in str(unfinished)
            assert [a["label"] for a in unfinished["reply"]["answers"]] == ["Phone", "Desktop", "Edit draft…"]
            edit = dict(do="read_answer", need=unfinished["id"], seen=unfinished["seen"])
            before = len(shown)
            assert ask("POST", "/v1/home/act", edit) == dict(result="answer_draft", text="North wind", room=[6, 190])
            # [queue.changed] A status change can reach the old grid,
            # then a clear screen, then the question at its new width.
            until("the timer", lambda: b"Working (7s)" in shown[before:])
            (home / "refresh").touch()
            until("the empty pane", lambda: b"\x1b[2J\x1b[1;1H" in shown[before:])
            (home / "redraw").touch()
            until("the draft back in the pane during editing", lambda: b"North\r\n       wind" in shown[before:])
            assert not (home / "erase").exists() or not (home / "erase").stat().st_size
            pending = question_item()
            assert pending and pending["seen"] == unfinished["seen"] and "North" not in str(pending)
            # [queue.changed] A refusal before Ctrl+U must leave the same
            # revision open so the person can correct their edit in Home.
            # Repeated spaces need one row. A wrap could hide a space.
            wrapped = "N" * 95 + "  " + "w" * 95
            for invalid in [wrapped, "Other", "Other (write an answer)", "x" * 220, "abc " * 249 + "abcd"]:
                refused = ask("POST", "/v1/home/act", dict(edit, do="answer", given=dict(text=invalid)))
                assert refused["result"] == "refused" and "Open" in refused["say"], refused
                retry = until("the original draft", lambda: (n := question_item()) and n["reply"].get("answers") and n)
                assert retry["seen"] == unfinished["seen"], (retry["seen"], unfinished["seen"])
                assert not (home / "erase").exists() or not (home / "erase").stat().st_size
            revised = dict(edit, do="answer", given=dict(text="South  wind"))
            before = len(shown)
            assert ask("POST", "/v1/home/act", revised)["result"] == "done"
            assert (home / "erase").read_bytes() == b"\x15"
            assert (home / "revised").read_bytes() == b"\x1b[200~South  wind\x1b[201~"
            assert (home / "editdraft-enter").read_bytes() == b"\r"
            until("the next question in the pane", lambda: b"Which name?" in shown[before:])
            os.write(terminal, b"z")
            back_at_prompt("editdraft")
            assert (home / "local").read_bytes() == b"z"

            # [queue.changed] The same screen can return for a new question.
            os.write(terminal, b"picknamed\r")
            again = until("another unfinished answer", question_item)
            assert ask("POST", "/v1/home/act", edit)["result"] == "refused"
            assert ask("POST", "/v1/home/act", revised)["result"] == "refused"
            named = dict(do="answer", need=again["id"], seen=again["seen"], given=dict(one="pick-2"))
            assert ask("POST", "/v1/home/act", named)["result"] == "done"
            assert (home / "named").read_bytes() == b"\x1b[A"
            assert (home / "picknamed-enter").read_bytes() == b"\r"
            back_at_prompt("picknamed")

            # The first submission leaves a single question with no position.
            os.write(terminal, b"queued\r")
            pair = until("two pending questions", question_item)
            assert "1 of 2" in pair["text"]
            pick = dict(do="answer", need=pair["id"], seen=pair["seen"], given=dict(one="pick-1"))
            assert ask("POST", "/v1/home/act", pick)["result"] == "done"
            last_item = until("last pending question", lambda: (n := question_item()) and "Which name?" in n["text"] and n)
            assert last_item["seen"] != pair["seen"]
            assert ask("POST", "/v1/home/act", pick)["result"] == "refused"
            reply = dict(do="answer", need=last_item["id"], seen=last_item["seen"], given=dict(text="Alpha"))
            assert ask("POST", "/v1/home/act", reply)["result"] == "done"
            assert (home / "pick").read_bytes() == b"\r"
            assert (home / "final_paste").read_bytes() == b"\x1b[200~Alpha\x1b[201~"
            assert (home / "final_enter").read_bytes() == b"\r"
            back_at_prompt("queued")

            os.write(terminal, b"question\r")
            item = until("an answerable question", question_item)
            assert "Which target?" in item["text"], item
            assert [a["label"] for a in item["reply"]["answers"]] == ["Desktop", "Phone"], item
            choose = dict(do="answer", need=item["id"], seen=item["seen"], given=dict(one="pick-2"))
            assert ask("POST", "/v1/home/act", choose)["result"] == "done"
            assert (home / "arrow").read_bytes() == b"\x1b[B"
            assert (home / "enter").read_bytes() == b"\r"
            assert ask("POST", "/v1/home/act", choose)["result"] == "refused"
            back_at_prompt("question")

            # The client sees Enter, then the reader disconnects before the receipt.
            os.write(terminal, b"lost\r")
            again = until("an identical question", question_item)
            assert again["seen"] != item["seen"]
            assert ask("POST", "/v1/home/act", choose)["result"] == "refused"
            once = dict(do="answer", need=again["id"], seen=again["seen"], given=dict(one="pick-1"))
            connection = send("POST", "/v1/home/act", once)
            until("the first Enter", lambda: (home / "once").exists() and (home / "once").stat().st_size)
            connection.close()
            assert ask("POST", "/v1/home/act", once)["result"] == "refused"
            (home / "settle").write_text("ready\n")
            assert (home / "once").read_bytes() == b"\r"
            back_at_prompt("lost")
            assert ask("POST", "/v1/home/act", once)["result"] == "refused"
            says("idle")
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
