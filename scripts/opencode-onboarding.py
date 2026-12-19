#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Replay setup with a synthetic key. Allow only loopback in the test environment.

python3 -I scripts/opencode-onboarding.py target/debug/vapor /path/to/opencode
"""

import errno
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def interact(command, env, home, width, steps, status):
    """Drive the visible prompts only. Never copy terminal output into a log."""
    main, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, width, 0, 0))
        child = subprocess.Popen(command, cwd=home, env=env, start_new_session=True,
                                 stdin=slave, stdout=slave, stderr=slave)
    finally:
        os.close(slave)
    try:
        deadline = time.monotonic() + 120
        frame = b""
        while time.monotonic() < deadline:
            if not select.select([main], [], [], 0.2)[0]:
                if child.poll() is not None:
                    break
                continue
            try:
                block = os.read(main, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
            if not block:
                break
            if b"\x1b[6n" in block:
                os.write(main, b"\x1b[1;1R")
            if b"\x1b[c" in block:
                os.write(main, b"\x1b[?1;2c")
            frame = (frame + block)[-131072:]
            visible = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", frame).lower()
            if steps and steps[0][0] in visible:
                _, answer = steps.pop(0)
                if answer is None:
                    require(not steps, "Stopped before the last expected prompt")
                    return
                if answer:
                    os.write(main, answer)
                frame = b""
        if steps:
            raise RuntimeError(f"Missing prompt {steps[0][0]!r} at width {width}")
        require(child.wait(timeout=5) == status, "Unexpected setup exit")
    finally:
        os.close(main)
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()


def replay(vapor, opencode, home):
    command = [str(vapor), "opencode"]
    bin_dir = Path(home, "bin")
    bin_dir.mkdir()
    (bin_dir / "opencode").symlink_to(opencode)
    env = dict(HOME=home, TMPDIR=home, PATH=f"{bin_dir}:/usr/bin:/bin",
               TERM="xterm-256color", LANG="en_US.UTF-8",
               OPENROUTER_API_KEY="ignored", OPENCODE_CONFIG_CONTENT="invalid")

    def check(*args, status=0):
        result = subprocess.run(command + list(args), env=env, cwd=home, timeout=90,
                                stdin=subprocess.DEVNULL, capture_output=True)
        require(result.returncode == status, f"Unexpected exit for {args}")
        return result

    def play(steps, *args, width=60, status=0):
        interact(command + list(args), env, home, width, steps, status)

    # Refuse to start the interactive installer with a mismatched binary.
    require(b"No OpenRouter models" in check("models", status=1).stderr,
            "Supply the pinned OpenCode executable and a fresh profile")
    check("install")
    check("--auto", status=2)
    check("--model", "example/model", status=1)
    connect = b"connect in opencode"
    choose = b"number or filter"
    confirm = b"start in this folder"
    play([(connect, b"\r")])
    play([(b"api key", b"\x03")], "login", status=1)
    require(b"No OpenRouter models" in check("models", status=1).stderr,
            "Interrupted sign-in left a connected account")
    play([(connect, b"y\r"), (b"api key", b"fixture-invalid\r"),
          (choose, b"qwen\r"), (choose, b"1\r"), (confirm, b"\r")])
    models = check("models").stdout.splitlines()
    play([(b"that model is unavailable", b"")], "--model", "fixture/absent", status=1)
    require(b"last 7 days" in check("usage").stdout, "Expected seven-day usage")
    Path(home, "opencode.json").write_text("invalid")
    for family, width in [(b"qwen", 120), (b"deepseek", 60)]:
        selected = next(m for m in models if m.startswith(family + b"/"))
        play([(confirm, b"y\r"), (family, None)], "--model", selected.decode(), width=width)
    play([(b"account to log out", b"\r")], "logout")
    require(b"No OpenRouter models" in check("models", status=1).stderr,
            "Logout left OpenRouter connected")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as home:
        replay(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True), home)
    print("OpenCode setup, cancellation, usage, model switches, and logout passed at 60 and 120 columns.")
