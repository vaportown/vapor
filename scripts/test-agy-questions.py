# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Replay setup and questions through installed agy, Vapor, and a loopback Gemini service.

Run with Python 3.11+, agy on PATH, and a folder containing vapor and vapord.
Tested with agy 1.6.7. The client has an empty home, an empty workspace, an
embedded server, and a dummy provider. No login or model subscription is used.
Run with --cases choice --columns 40 60 80 120 to check interactive startup.
"""
import argparse
import contextlib
import fcntl
import http.client
import http.server
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import termios
import threading
import time


# Each pair names a client question and the user's choice indexes or free text.
def one(title, options, choice):
    return (dict(question=title, options=options), choice)


def many(title, options, *choices):
    return (dict(question=title, options=options, is_multi_select=True), list(choices))


TARGET = one("Which target?", ["Desktop", "Phone"], 1)
FORMATS = many("Which formats?", ["PNG", "JPEG", "SVG"], 0, 2)
WHEN = one("When should the build run?", ["Morning", "Afternoon"], "Tuesday at noon")
CASES = {
    "choice": [TARGET],
    "recommended": [one("Ship when?", ["(Recommended) Friday", "Today"], 0)],
    "several": [FORMATS],
    "write": [WHEN],
    "unicode": [one("表示する言語は？", ["Français", "日本語", "العربية"], 2)],
    "wrapped": [one("Which view?", ["Show the active session on the " + p
                                    for p in ("desktop", "phone")], 1)],
    "line-break": [one("Ready for review.\nWhich scope?", ["This change", "All changes"], 0)],
    "long": [one("A report. " * 75 + "Where?", ["Archive", "Inbox"], 1)],
    "numbered": [one("Choose a run.", [f"Run {i}" for i in range(1, 33)], 31)],
    "quotes": [one('Use "bundle" or "pack"?', ['Use "bundle"', 'Use "pack"'], 1)],
    "commas": [many("Where?", ["Paris, France", "Rome, Italy", "Lisbon"], 0, 2)],
    "punctuation": [many("Which labels?", ["Ops / QA", "Build + ship", "One: Two"], 2, 0)],
    "single-of-many": [many("Pick one or more.", ["A", "B", "C"], 1)],
    "free-unicode": [one("Name the output.", ["Result", "Report"], "海辺の café")],
    "mixed": [TARGET, FORMATS, WHEN],
    "status-before": [one("Build finished. Tests pass. Next step?", ["Merge", "Wait"], 1)],
    "same-prefix": [one("What goes in the report?", ["Note", "Notes", "Notes + charts"], 1)],
    "case": [one("Which environment variable?", ["path", "PATH", "Path"], 2)],
    "numeric": [many("Which run numbers?", ["10", "2", "1"], 0, 2)],
    "markdown": [one("**Which file** to open?", ["`one.txt`", "[two](local)"], 0)],
    "emoji": [many("Choose icons", ["🎛️", "🏗️", "🎲"], 1, 0)],
    "rtl": [one("أي مجلد؟", ["سجل", "أرشيف"], 0)],
    "combining": [one("Choose a word.", ["cafe\u0301", "café"], 0)],
    "write-json": [one("Custom payload?", ["Default", "Minimal"], '{"a":"b,c"}')],
    "windows-path": [one("Where to put the folder?", ["Here", "Desktop"], r"C:\Work files\Beta")],
    "quoted-list": [many("Select exports.", ['"red, blue"', "yellow", "pink, green"], 2, 0)],
    "several-all": [many("What should we render?", ["HTML", "PDF", "Markdown"], 0, 1, 2)],
    "max-label": [one("Select paragraph.", ["x" * 512, "Short"], 0)],
    "sparse": [many("Which tests?", [f"Test {i}" for i in range(32)], 31, 12, 0)],
    "mixed-commas": [WHEN, many("Destination?", ["Paris, France", "Lima, Peru"], 1)],
    "repeat-labels": [one(f"Include {s}?", ["Yes", "No"], i % 2)
                      for i, s in enumerate(["themes", "plugins", "fonts"])],
    "group": [one(f"Where does part {i} go?", ["Left", "Right"], i % 2) for i in range(8)],
}


class Gemini(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if ":streamGenerateContent" not in self.path:
            return self.send_error(404)
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        fixture = self.server
        tools = [f["name"] for t in data.get("tools", []) for f in t.get("functionDeclarations", [])]
        part = {"text": "The example is complete."}
        for item in data["contents"]:
            for entry in item["parts"]:
                reply = entry.get("functionResponse")
                if reply and reply.get("name") == "ask_question":
                    fixture.answers.append(reply["response"])
        # A separate request may name the session before the turn starts.
        if "ask_question" in tools and not fixture.sent:
            fixture.sent = True
            part = {"functionCall": {"name": "ask_question", "args": {"questions": fixture.fields}},
                    "thoughtSignature": "c2lnbmF0dXJl"}
        value = {"candidates": [{"content": {"role": "model", "parts": [part]},
                                 "finishReason": "STOP", "index": 0}],
                 "usageMetadata": {"promptTokenCount": 25, "candidatesTokenCount": 16,
                                   "totalTokenCount": 41}}
        body = ("data: " + json.dumps(value) + "\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def onboarding():
    """For check-clients.py with agy alone, skip sharing and trust only the empty fixture."""
    yield "Next", lambda b: b"[Next]" in b, b"\r"
    yield "optional sharing", lambda b: b"[Done]" in b and b"[ ]" in b, b"\x1b[B"
    yield "button row", bool, b"\x1b[C"
    # 1.6.7 highlights Done where 1.6.4 showed Confirm.
    yield "selected Done", lambda b: b"Confirm" in b or re.search(rb"> +Done ", re.sub(rb"\x1b\[[0-9;]*m", b"", b)), b"\r"
    yield "test folder", lambda b: b"Yes, I trust this folder" in b, b"\r"


def drive(home, bins, server, fields, columns, version):
    work = home / "work"
    work.mkdir()
    (home / "bin").mkdir()
    (home / "bin/agy").symlink_to(shutil.which("agy"))
    (home / "config").mkdir()
    # A standby judge would start a second agy in the same temporary home.
    settings = home / ".config/vapor"
    settings.mkdir(parents=True)
    (settings / "approvals.json").write_text('{"judges":[],"elevated_judges":[]}')
    address = str(home / "d.sock")
    env = dict(HOME=str(home), PATH=f"{home}/bin:{bins}:/usr/bin:/bin", TERM="xterm-256color",
               LANG="en_US.UTF-8", DO_NOT_TRACK="1", VAPOR_DISABLE_UPDATES="1",
               VAPOR_DAEMON_URL=f"unix://{address}")
    command = [bins / "vapord", "--state", home / ".config/vapor/pool.json",
               "--probe-interval-secs", "600", "--socket", address]
    terminal = pid = None

    def send(method, path, body=None):
        """Only the isolated daemon in this disposable test home."""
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

    def request(route, body=None):
        conn = send("GET" if body is None else "POST", route, body)
        if conn is None:
            return None
        with conn:
            reply = http.client.HTTPResponse(conn)
            reply.begin()
            assert reply.status == 200, (route, reply.status)
            return json.loads(reply.readline())

    def until(what, found, timeout=12):
        end = time.monotonic() + timeout
        while not (value := found()):
            assert time.monotonic() < end, what
            if terminal is None:
                time.sleep(0.02)
            elif select.select([terminal], [], [], 0.04)[0]:
                with contextlib.suppress(OSError):
                    chunk = os.read(terminal, 65536)
                    assert chunk or what == "print mode exit", what
            if server.answers and what == "question":
                raise AssertionError("Client finished without a Vapor answer")
        return value

    def answer(title, options, choice):
        def question():
            items = request(f"/v1/home/feed?format={version}")["all"]["needs"]
            return next((n for n in items if n["id"].startswith("native-")
                         and n["seen"] not in seen), None)

        n = until("question", question)
        seen.add(n["seen"])
        assert n["kind"] == "question" and title in n["text"], "Wrong prompt"
        controls = n["reply"]["answers"]
        assert [a["label"] for a in controls[:len(options)]] == options, "Changed labels"
        if isinstance(choice, list):
            assert n["reply"]["with"] == "several"
            given = dict(several=[controls[i]["id"] for i in choice])
            value = [options[i] for i in choice]
        elif isinstance(choice, str):
            given = dict(text=choice)
            value = choice
        else:
            given = dict(one=controls[choice]["id"])
            value = options[choice]
        act = dict(do="answer", need=n["id"], seen=n["seen"], given=given)
        # A mismatched revision and a second submission both have to fail.
        for payload, result in [(dict(act, seen="stale"), "refused"),
                                (act, "done"), (act, "refused")]:
            assert request("/v1/home/act", payload)["result"] == result, result
        return value

    daemon = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    seen = set()
    try:
        until("daemon", lambda: request("/v1/health"))
        request("/v1/accounts", dict(id="antigravity:work", label="Work", provider="antigravity",
                                    config_dir=str(home / "config"), readiness="ready",
                                    active_sessions=0, active_frontier_sessions=0, supports_images=True))
        env.update(GEMINI_API_KEY="fixture-only", AGY_CLI_DISABLE_AUTO_UPDATE="true",
                   GOOGLE_GEMINI_BASE_URL=f"http://127.0.0.1:{server.server_port}",
                   HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1",
                   NO_PROXY="localhost,127.0.0.1")
        pid, terminal = pty.fork()
        if pid == 0:
            os.chdir(work)
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 44, columns or 100, 0, 0))
            mode = "auto" if columns else "off"
            os.execve(bins / "vapor", ["vapor", "agy", "--no-primer", "--approvals", mode,
                                      "--no-server", "--settings", '{"modelProvider":"gemini"}',
                                      "-i" if columns else "-p", "Ask the example question."], env)
        if columns:
            # [approvals.judge] No input from the test. Vapor has to reach
            # the first turn from a fresh profile in the empty directory.
            until("client setup", lambda: server.sent, timeout=30)
        expected = {q["question"]: answer(q["question"], q["options"], choice)
                    for q, choice in fields}
        if len(fields) > 1:
            answer("Send these answers together?", ["Send answers", "Return to client"], 0)
        until("next model request", lambda: server.answers)
        assert len(server.answers) == 1
        # Antigravity returns pre-tool feedback in an error envelope. It has
        # no replacement result on this hook. Check each value in that envelope.
        got = json.loads(server.answers[0]["error"].split("Their answers are ", 1)[1])
        # Older versions joined simple lists. This is unambiguous only when
        # no label contains a comma. Never split a comma inside a label.
        for title, selected in expected.items():
            if (version < 10 and isinstance(selected, list) and all("," not in s for s in selected)
                    and got.get(title) == ", ".join(selected)):
                got[title] = selected
        assert got == expected, "Wrong values"
        # In print mode the client finishes the turn and writes its cache
        # after the model receives the answers. Drain its terminal until exit
        # before the temporary home goes away.
        if not columns:
            _, status = until("print mode exit", lambda: (done := os.waitpid(pid, os.WNOHANG))[0] and done)
            pid = None
            assert os.waitstatus_to_exitcode(status) == 0, status
    finally:
        if pid:
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, signal.SIGTERM)
        if terminal is not None:
            os.close(terminal)
        if pid:
            os.waitpid(pid, 0)
        daemon.terminate()
        daemon.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bins", type=Path)
    parser.add_argument("--cases", nargs="+", choices=list(CASES), default=list(CASES))
    parser.add_argument("--columns", nargs="+", type=int, default=[0, 40, 60, 80, 120],
                        help="Use 0 for print mode.")
    contract = Path(__file__).resolve().parents[1] / "crates/vapor-proto/src/home.rs"
    parser.add_argument("--format", type=int, default=int(re.search(
        r"\bFORMAT: u32 = (\d+);", contract.read_text())[1]))
    args = parser.parse_args()
    assert shutil.which("agy") and __debug__
    total = passed = 0
    for columns in args.columns:
        for key in args.cases:
            total += 1
            start = time.monotonic()
            ok = False
            fields = CASES[key]
            with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Gemini) as server:
                server.sent, server.answers = False, []
                server.fields = [q for q, _ in fields]
                threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
                try:
                    with tempfile.TemporaryDirectory(dir="/tmp", prefix="vag-") as folder:
                        drive(Path(folder).resolve(), args.bins.resolve(), server,
                              fields, columns, args.format)
                    ok = True
                    passed += 1
                except (AssertionError, ValueError, IndexError, KeyError, OSError) as error:
                    print(key, columns, type(error).__name__, str(error)[:80], flush=True)
                finally:
                    server.shutdown()
            print("PASS" if ok else "FAIL", key, columns, round(time.monotonic() - start, 2),
                  flush=True)
    print(f"{passed} of {total} calls returned the expected feedback")
    return int(passed != total)


if __name__ == "__main__":
    raise SystemExit(main())
