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
frames = json.loads((folder / "agent-v1.json").read_text())
events = folder / "events"


def event(text):
    with events.open("a") as log:
        print(text, file=log)


def send(value, minimum=0):
    data = json.dumps(value).encode().ljust(minimum)
    try:
        sys.stdout.buffer.write(struct.pack(">I", len(data)) + data)
        sys.stdout.buffer.flush()
    except BrokenPipeError:
        # A client may reject the length before reading the padded greeting.
        os._exit(0)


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
if mode == "offline":
    send(dict(provider=provider, version=1, ready=False, issue="providerUnavailable"))
    sys.exit(0)
other = "claude" if provider == "codex" else "codex"
greeting = dict(frames["greeting"], provider=other if mode == "wrong" else provider)
if mode == "old":
    greeting["version"] -= 1
send(greeting, frames["limit"] + 1 if mode == "oversize" else 0)
header = sys.stdin.buffer.read(4)
if not header:
    sys.exit(0)
size, = struct.unpack(">I", header)
assert 0 < size <= frames["limit"]
request = json.loads(sys.stdin.buffer.read(size))
expected = frames["request"]
assert request.keys() == expected.keys()
assert request["version"] == expected["version"]
assert request["prompt"].keys() == expected["prompt"].keys()
assert 1 <= request["prompt"]["maxTokens"] <= expected["prompt"]["maxTokens"]
event(json.dumps(request["prompt"], ensure_ascii=False))
if mode == "lost":
    sys.exit(0)
if mode == "wait":
    assert sys.stdin.buffer.read() == b""
    event("cancelled")
else:
    send(frames["reply"])
