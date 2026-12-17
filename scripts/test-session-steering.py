#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Drive the real host and wrapper against a disposable Codex PTY and private control socket."""

import argparse
import base64
from functools import partial
import hashlib
import json
from pathlib import Path
import runpy
import socket
import struct
import subprocess
import sys
import tempfile
import threading

fixture = runpy.run_path(str(Path(__file__).with_name("test-session-approval.py")))
process, wait_for = fixture["process"], fixture["wait_for"]
THREAD = "11111111-2222-4333-8444-555555555555"
TURN = "aaaaaaaa-2222-4333-8444-555555555555"
NEXT = "bbbbbbbb-2222-4333-8444-555555555555"
TEXT = "Use the second mirror."
CLIENT = r"""
import os, select, sys, tty
from pathlib import Path
if not os.isatty(0):
    sys.exit(1)
tty.setraw(0)
home=Path(os.environ["HOME"])
if (home / "records").exists():
    path=home/"profile/sessions/2026/12/17/rollout-2026-12-17T12-34-56-11111111-2222-4333-8444-555555555555.jsonl"
    path.parent.mkdir(mode=0o700, parents=True)
    os.umask(0o077)
    writer=path.open("ab",buffering=0)
    writer.write((home / "records").read_bytes())
last=None
while True:
    frame=(home / "screen").read_bytes()
    if frame != last:
        os.write(1,frame)
        last=frame
    if select.select([0],[],[],.03)[0]:
        data=os.read(0,1024)
        if not data:
            break
        with (home/"keys").open("ab") as out:
            out.write(data)
"""


def read_frame(stream):
    start = stream.read(2)
    if not start:
        return None
    assert len(start) == 2 and start[0] == 129 and start[1] & 128
    size = start[1] & 127
    assert size != 127
    if size == 126:
        size = struct.unpack(">H", stream.read(2))[0]
    assert size < 4096
    mask = stream.read(4)
    raw = stream.read(size)
    return json.loads(bytes(c ^ mask[i % 4] for i, c in enumerate(raw)))


class Script:
    """The server permits reads and one exact correction. It never executes text."""

    def __init__(self, home):
        self.home = home
        self.turn = TURN
        self.flags = []
        self.effects = []
        self.failed = []
        self.stop = threading.Event()

    def exchange(self, peer):
        peer.settimeout(2)
        with peer.makefile("rb") as stream:
            key = None
            for _ in range(16):
                line = stream.readline(1024)
                if line == b"\r\n":
                    break
                if line.lower().startswith(b"sec-websocket-key:"):
                    key = line.split(b":", 1)[1].strip()
            assert key is not None
            magic = key + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
            accept = base64.b64encode(hashlib.sha1(magic).digest())
            peer.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n"
                         b"Connection: Upgrade\r\nSec-WebSocket-Accept: " + accept + b"\r\n\r\n")
            for _ in range(8):
                request = read_frame(stream)
                if request is None:
                    return
                method, params = request["method"], request["params"]
                if method == "initialize":
                    result = {"codexHome": str(self.home / "profile")}
                elif method == "initialized":
                    continue
                elif method == "thread/turns/list":
                    assert params == dict(threadId=THREAD, limit=1, sortDirection="desc", itemsView="notLoaded")
                    result = {"data": [dict(id=self.turn, status="inProgress", itemsView="notLoaded")]}
                elif method == "thread/read":
                    assert params == dict(threadId=THREAD, includeTurns=False)
                    result = {"thread": dict(id=THREAD, cwd=str(self.home / "project"),
                                              threadSource="user", originator="codex-tui",
                                              status=dict(type="active", activeFlags=self.flags))}
                else:
                    assert method == "turn/steer" and not self.flags and self.turn == TURN
                    assert params == dict(threadId=THREAD, expectedTurnId=TURN,
                                          input=[dict(type="text", text=TEXT)])
                    self.effects.append(params)
                    result = {"turnId": TURN}
                body = json.dumps(dict(id=request["id"], result=result)).encode()
                length = bytes([len(body)]) if len(body) < 126 else b"\x7e" + struct.pack(">H", len(body))
                peer.sendall(b"\x81" + length + body)

    def serve(self, listener):
        try:
            while not self.stop.is_set():
                try:
                    peer, _ = listener.accept()
                except socket.timeout:
                    continue
                with peer:
                    self.exchange(peer)
        except Exception as error:
            self.failed.append(error)


def tool_records(home):
    def row(kind, **payload):
        return json.dumps(dict(type=kind, timestamp="2026-12-17T12:34:56.123Z", payload=payload)) + "\n"

    records = row("session_meta", id=THREAD, cwd=str(home / "project"), model_provider="openai",
                  originator="codex-tui", source="cli", thread_source="user")
    records += row("event_msg", type="task_started", turn_id=TURN)
    for external, tool in [("first", "read_file"), ("third", "exec_command"), ("second", "exec_command")]:
        records += row("response_item", type="function_call", call_id=external, name=tool,
                       arguments="Private synthetic input")
    (home / "records").write_text(records)


def check(vapor, home, env, account, frame, request, running, person, *, activity_probe=None):
    profile = home / "profile"
    fake = home / "bin/codex"
    fake.write_text("#!" + sys.executable + "\n" + CLIENT)
    fake.chmod(0o700)
    account = dict(account, id="codex:fixture", provider="codex", config_dir=str(profile))
    assert request("/v1/accounts", account)[0] // 100 == 2
    rule = "─" * 40
    working = "\r\n".join(["\x1b[2J\x1b[H• Working (2s • esc to interrupt)", rule,
                           "› Ask Codex to do anything", rule, "  gpt-5.4 default · " + THREAD,
                           "  ← for agents · ? for shortcuts"])
    if activity_probe:
        tool_records(home)
        working = working.replace("[H• Working", "[999;1H• Running private")
    (home / "screen").write_text(working)
    endpoint = profile / "app-server-control/app-server-control.sock"
    endpoint.parent.mkdir(mode=0o700)
    script = Script(home)
    with process([vapor, "codex", "--no-primer", "--approvals", "off"], home / "project",
                 dict(env, VAPOR_CODEX_BIN=str(fake), VAPOR_DISABLE_UPDATES="1")) as wrapper:
        task = wait_for(lambda: running(wrapper.pid), "Codex wrapper did not enroll")
        subject = dict(host_id="fixture-host", task_id=task["id"], session_id=task["session_id"],
                       created_at_secs=task["created_at_secs"])

        def call(op, data):
            if script.failed:
                raise script.failed[0]
            return person("input", op, data)

        def offer(ready=False, idle=False):
            code, current = call("read", subject)
            if code == 200 and bool(current.get("steer_turn")) == ready and current["idle"] == idle:
                return current

        def message(current, n):
            return dict(target=current["target"], prompt_revision=current["prompt_revision"],
                        request_id=f"{n:032x}", timing="steer", text=TEXT, steer_turn=current["steer_turn"])

        def refused(current, n):
            attempted = message(current, n)
            assert call("send", attempted) == (200, dict(request_id=attempted["request_id"], phase="refused"))

        unsupported = wait_for(offer, "a missing server must not offer steering")
        if not activity_probe:
            refused(dict(unsupported, steer_turn="c" * 32), 4)
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(endpoint))
            endpoint.chmod(0o600)
            listener.settimeout(.2)
            listener.listen(4)
            worker = threading.Thread(target=script.serve, args=(listener,), daemon=True)
            worker.start()
            try:
                first = wait_for(lambda: offer(True), "the working turn did not accept steering")
                if activity_probe:
                    def identified():
                        row = running(wrapper.pid)
                        if row and row.get("headline") == "Running commands" and row.get("facets", {}).get("vapor.native_session"):
                            return row

                    task = wait_for(identified, "missing active Codex conversation")
                    snapshot = request("/v1/snapshot")[1]

                    def observe(current, expected):
                        # Only the subject, pool and opaque offer are replayed.
                        # The test must find the file on the real wrapper's child.
                        check = subprocess.run(
                            [activity_probe, "--nocapture", "--exact",
                             "terminal_reads::activity::tests::a_local_client_must_own_the_same_rollout_and_turn_throughout_the_read"],
                            input=json.dumps([snapshot, task, current, expected]).encode(),
                            cwd=home, env=dict(env, VAPOR_TEST_TOOL_OBSERVATION="1"), timeout=8,
                            capture_output=True)
                        assert check.returncode == 0 and b"Verified the packaged tool observation." in check.stdout, "tool observation failed"

                    observe(offer(True), 2)
                    observe(unsupported, None)
                    script.turn = NEXT
                    changed = wait_for(lambda: (v := offer(True)) and v["steer_turn"] != first["steer_turn"] and v,
                                       "missing turn replacement")
                    observe(changed, None)
                    assert not script.effects and not (home / "keys").exists()
                    return
                delivery = message(first, 1)
                key = dict(subject=subject, request_id=delivery["request_id"])
                assert call("send", delivery)[0] == 200
                # Intentionally discard the initial receipt and check its ID.
                submitted = (200, dict(request_id=key["request_id"], phase="submitted"))
                wait_for(lambda: call("status", key) == submitted, "missing exact turn receipt")
                assert call("send", delivery) == submitted
                script.turn = NEXT
                def replacement():
                    current = offer(True)
                    if current and current["steer_turn"] != first["steer_turn"]:
                        return current

                second = wait_for(replacement, "a changed turn must replace the previous offer")
                refused(first, 2)
                script.flags = ["waitingOnApproval"]
                wait_for(offer, "an approval must suspend steering")
                refused(second, 3)
                update = home / "next-screen"
                update.write_text(frame("CODEX_IDLE"))
                update.replace(home / "screen")
                wait_for(lambda: offer(idle=True), "the session did not return to idle")
                assert len(script.effects) == 1
                assert not (home / "keys").exists(), "steering typed into the terminal"
            finally:
                script.stop.set()
                worker.join(3)
                assert not worker.is_alive()
            if script.failed:
                raise script.failed[0]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument("--person-cli", type=int, metavar="PARENT_NETNS_INODE")
    parser.add_argument("--activity-probe", type=Path, help="Vapor library test executable for local counts")
    args = parser.parse_args()
    run = partial(check, activity_probe=args.activity_probe.resolve() if args.activity_probe else None)
    with tempfile.TemporaryDirectory(prefix="vst-", dir="/tmp") as directory:
        fixture["exercise"](args.package.resolve(), Path(directory).resolve(), args.person_cli, False, run)
    if args.activity_probe:
        print("Two native starts counted. An old offer and a replacement showed no count.")
        sys.exit(0)
    print("The host confirmed one correction. A changed turn refused it and no key reached the terminal.")
