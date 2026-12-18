#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Read the same synthetic mixed reply in the Linux and Windows packages."""

import base64
import codecs
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import runpy
import select
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time
from urllib.parse import urlencode


NATIVE = "12345678-4321-4000-8000-123456789abc"
SECRET = "HiddenPrivateJasmine618"
PDF = b"%PDF-1.7\n%%EOF\n"


def transcript(home):
    path = home / ".claude" / "projects" / "sample" / (NATIVE + ".jsonl")
    path.parent.mkdir(parents=True)
    source = Path(__file__).with_name("mixed-reply-source.jsonl").read_text(encoding="utf-8")
    assert SECRET in source
    with path.open("xb") as file:
        file.write(source.encode())
    return path


class Screen:
    """Collect changed cells. A frame need not repeat a label it already painted."""

    def __init__(self):
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self.pending = ""
        self.resize(30, 120)

    def resize(self, rows, cols):
        self.grid = [[" "] * cols for _ in range(rows)]
        self.x = self.y = 0

    def paint(self, data):
        for char in self.decoder.decode(data):
            if self.pending:
                self.pending += char
                assert len(self.pending) < 256
                if len(self.pending) < 3 or ord(char) < 64:
                    continue
                values = self.pending[2:-1].strip("?>").split(";")
                n, *rest = [int(value) if value.isdigit() else 1 for value in values]
                self.pending = ""
                if char in "Hf":
                    self.y, self.x = n - 1, (rest or [1])[0] - 1
                elif char == "G":
                    self.x = n - 1
                elif char == "d":
                    self.y = n - 1
                elif char == "C":
                    self.x += n
                elif char == "D":
                    self.x -= n
                elif char == "A":
                    self.y -= n
                elif char == "B":
                    self.y += n
                elif char == "J" and n == 2:
                    self.resize(len(self.grid), len(self.grid[0]))
                elif char == "K" and 0 <= self.y < len(self.grid) and 0 <= self.x < len(self.grid[0]):
                    self.grid[self.y][self.x:] = [" "] * (len(self.grid[0]) - self.x)
            elif char == "\x1b":
                self.pending = char
            elif char == "\r":
                self.x = 0
            elif char == "\n":
                self.y += 1
            elif ord(char) >= 32:
                if 0 <= self.y < len(self.grid) and 0 <= self.x < len(self.grid[0]):
                    self.grid[self.y][self.x] = char
                self.x += 1
        return "\n".join("".join(row).rstrip() for row in self.grid)


def terminal(vapor, home, env):
    def own_terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    def resize(fd, rows, cols):
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    master, slave = pty.openpty()
    resize(slave, 30, 120)
    child = subprocess.Popen([vapor, "tui", "--no-graphics"], cwd=home, env=env,
                             stdin=slave, stdout=slave, stderr=slave, preexec_fn=own_terminal)
    os.close(slave)
    deadline = time.monotonic() + 30
    screen = Screen()

    def expect(key, text):
        if key:
            os.write(master, key)
        until = min(deadline, time.monotonic() + 6)
        frame = ""
        size = 0
        while text not in frame:
            left = until - time.monotonic()
            if left <= 0 or not select.select([master], [], [], left)[0]:
                raise AssertionError((text, frame))
            chunk = os.read(master, 16384)
            size += len(chunk)
            assert chunk and size < 2 * 1024 * 1024 and child.poll() is None
            frame = screen.paint(chunk)
            assert SECRET not in frame

    try:
        expect(b"", "Session detail")
        expect(b".", "Read chapters")
        expect(b"\x1b[B\r", "Latest turn 1")
        expect(b"x", "Published.")
        screen.resize(14, 30)
        resize(master, 14, 30)
        expect(b"", "c More")
        expect(b"\x1b[F", "Finish here.")
        expect(b"c", "c Back")
        expect(b"]s\x1b[F", "Final bar.")
        assert not list(home.glob("vapor-*"))
        expect(b"\x1b", "Finish here.")
        expect(b"]", "Page 4")
        expect(b"]", "Rehearsal")
        expect(b"[", "Page 4")
        expect(b"s", "Saved ./")
        expect(b"x", "Latest turn 1")
        os.write(master, b"\x03")
        # Drain the final frames before joining. A full PTY blocks the writer even during exit.
        until = time.monotonic() + 6
        while child.poll() is None:
            assert time.monotonic() < until, "terminal did not close"
            if select.select([master], [], [], 0.05)[0]:
                try:
                    if not os.read(master, 16384):
                        break
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
        assert child.wait(timeout=2) == 0
        saved, = home.glob("vapor-*")
        assert saved.suffix == ".pdf" and saved.read_bytes() == PDF
    finally:
        os.close(master)
        if child.poll() is None:
            child.kill()
            child.wait(timeout=5)


def recover(api, path, sync, turn, original):
    # Withdraw just the first inline source. No stale preview may become the next one.
    prompt, answer = map(json.loads, path.read_text().splitlines())
    blocks = answer["message"]["content"]
    assert blocks.pop(2)["inlineData"]["mimeType"] == "audio/wav"
    path.write_text("".join(json.dumps(row) + "\n" for row in (prompt, answer)))
    sync()

    def attachment(revision, item):
        query = dict(turn, attachment_id=item["id"], expected_revision=revision)
        return api("/v1/history/attachment?" + urlencode(query))

    audio, *survivors = original["attachments"]
    old = original["source_revision"]
    stale = attachment(old, survivors[0])
    assert stale["state"] == "unavailable" and "base64" not in stale
    refreshed = api("/v1/history/turn?" + urlencode(turn))
    revision = refreshed["source_revision"]
    assert revision != old and refreshed == dict(original, source_revision=revision, attachments=survivors)
    missing = attachment(revision, audio)
    assert missing["state"] == "unavailable" and "base64" not in missing
    payloads = [blocks[2]["inlineData"]["data"], blocks[3]["inlineData"]["data"],
                base64.b64encode(b"graph LR\nA-->B\n").decode(), blocks[5]["image_url"].split(",", 1)[1]]
    assert len(survivors) == len(payloads)
    for item, payload in zip(survivors, payloads):
        reply = attachment(revision, item)
        assert (reply["state"], reply["source_revision"], reply["id"], reply["kind"], reply["base64"]) == (
            "ready", revision, item["id"], item["kind"], payload)
    path.unlink()
    withheld = api("/v1/history/turn?" + urlencode(turn))
    assert withheld["state"] == "unavailable" and "response" not in withheld and "attachments" not in withheld
    print("Withdrew audio, reopened the exact PDF, video, diagram and image, then withdrew the reply.")


def verify(vapor, home, env, account, frame, request, running, person):
    trail, = vapor.parent.glob("vapor-trail-*")
    path = transcript(home)

    def sync():
        subprocess.run([trail, "sync", "--claude", path], env=env, cwd=home,
                       check=True, stdout=subprocess.DEVNULL, timeout=15)

    sync()

    def api(path, body=None):
        status, data = request(path, body, True)
        assert status in (200, 201), (path, status)
        assert SECRET not in json.dumps(data)
        return data

    task = api("/v1/sessions/adopt", dict(pid=0, provider="claude", account_id="example",
               host_id="fixture-host", session_id="wrapped", native_session_id=NATIVE, cwd=str(home)))
    current = dict(host_id="fixture-host", task_id=task["id"], session_id="wrapped")
    overview = api("/v1/history/chapters?" + urlencode(current))
    turn = dict(current, trail_session_id=overview["trail_session_id"], turn=1,
                exchange_id=overview["latest_turn"]["exchange_id"])
    full = api("/v1/history/turn?" + urlencode(turn))
    selection = dict(task_id=task["id"], session_id="wrapped",
                     trail_session_id=overview["trail_session_id"], reply_excerpt=True)
    compact = api("/v1/history/session-summaries", dict(host_id="fixture-host", tasks=[selection]))
    terminal(vapor, home, env)
    copy = dict(turn, attachment_id=full["attachments"][1]["id"], expected_revision=full["source_revision"])
    media = api("/v1/history/attachment?" + urlencode(copy))
    observed = dict(overview=overview, turn=full, compact=compact, media=media)
    expected = json.loads(Path(__file__).with_name("mixed-reply.json").read_text())
    assert observed == expected, "packaged reader and Windows reply fixture disagree"
    recover(api, path, sync, turn, full)


def main(binaries, parent_namespace):
    host = runpy.run_path(str(Path(__file__).resolve().parents[4] / "scripts/test-session-approval.py"))
    host["helpers"]["check_namespace"](parent_namespace)
    with socket.socket() as probe:
        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        probe.bind(("127.0.0.1", 7845))
        probe.listen(1)
    with tempfile.TemporaryDirectory(prefix="terminal-reply-") as directory:
        host["exercise"](binaries, Path(directory), parent_namespace, False, steering=verify)
    print("Read the full caption and saved the selected PDF from the packaged terminal and reader.")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(), int(sys.argv[2]))
