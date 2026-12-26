#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Disposable stand-in for Vapor. All state lives next to the copied fixture."""
import json
import os
from pathlib import Path
import struct
import sys

folder = Path(__file__).parent
mode = (folder / "mode").read_text()
events = folder / "events"


def event(text):
    with events.open("a") as log:
        print(text, file=log)


def send(value):
    data = json.dumps(value).encode()
    os.write(1, struct.pack(">I", len(data)))
    os.write(1, data)


args = sys.argv[1:]
if args == ["agent", "setup"]:
    event("setup")
    if mode == "delayed":
        sys.stdin.buffer.read()
        event("finished")
    sys.exit(0)

assert len(args) == 3 and args[0] == "agent" and args[2] == "--stdio"
assert "HOST_PRIVATE_TEXT" not in os.environ
provider = args[1]
event("check " + provider)
if mode == "oversize":
    os.write(1, bytes.fromhex("ffffffff"))
    sys.exit(0)
if mode == "offline":
    send(dict(provider=provider, version=1, ready=False, issue="providerUnavailable"))
    sys.exit(0)
send(dict(version=1, provider="other" if mode == "wrong" else provider, ready=True))
header = sys.stdin.buffer.read(4)
if not header:
    sys.exit(0)
size, = struct.unpack(">I", header)
request = json.loads(sys.stdin.buffer.read(size))
event(json.dumps(request["prompt"], ensure_ascii=False))
if mode == "wait":
    assert sys.stdin.buffer.read() == b""
    event("cancelled")
else:
    send(dict(text="<b>Use the wide shot.</b>"))
