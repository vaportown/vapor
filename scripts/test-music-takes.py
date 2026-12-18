#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Replay the Music SDK against a disposable host and an enrolled synthetic wrapper."""

import argparse
import json
import os
from pathlib import Path
import runpy
import shutil
import sys
import tempfile

ROOT = Path(__file__).resolve().parent
HOST = runpy.run_path(str(ROOT / "test-session-approval.py"))


def replay(vapor, home, env, account, frame, request, running, person):
    assert env["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")
    assert request("/v1/accounts", account)[0] // 100 == 2
    (home / "bin/vapor").symlink_to(vapor)
    # Only the wrapper's child can exercise its own access. It never inherits a
    # person token, and the fake executable cannot launch a real model.
    fixture = Path(env["VAPOR_CLAUDE_BIN"])
    fixture.write_text(f"#!{sys.executable}\n" + CHILD)
    with HOST["process"]([vapor, "claude", "--no-primer", "--approvals", "off"], home / "project", env) as wrapper:
        task = HOST["wait_for"](lambda: running(wrapper.pid), "no enrolled Music wrapper")
        (home / "subject").write_text(task["id"])
        ready = home / "result"
        HOST["wait_for"](ready.is_file, "the Music fixture did not finish", 110)
        assert ready.read_text() == "ok", (home / "error").read_text()[-1300:]
        assert running(wrapper.pid)["id"] == task["id"]
    print("Recovered two stored files, kept two distinct takes, reopened both and reproduced their WAVs.")


CHILD = r"""
import os, subprocess, sys, time
from pathlib import Path

home = Path(os.environ["HOME"])
assert os.environ["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")
assert os.environ.get("VAPOR_SESSION_ID")
until = time.monotonic() + 18
while not (home / "subject").is_file():
    assert time.monotonic() < until
    time.sleep(.05)
os.environ["PATH"] = str(home / "bin") + os.pathsep + os.defpath
with (home / "error").open("x") as errors:
    result = subprocess.run([os.environ["FIXTURE_NODE"], os.environ["FIXTURE_MUSIC_SCENE"],
                             os.environ["FIXTURE_MUSIC_PACKAGE"]],
                            timeout=95, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=errors)
(home / "pending").write_text("ok" if result.returncode == 0 else "failed")
(home / "pending").rename(home / "result")
time.sleep(12)
"""


# spec[verify app.music.project]
def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", type=Path, nargs="?", default=os.environ.get("VAPOR_MUSIC_BINARIES", "target/debug"),
                        help="Directory containing vapor and vapord")
    parser.add_argument("music", type=Path, nargs="?", default=os.environ.get("VAPOR_MUSIC_PACKAGE", "node_modules/vapor-music"),
                        help="Installed vapor-music 2.15.0 package")
    args = parser.parse_args()
    node = shutil.which("node")
    assert node, "Use Node.js with the installed Vapor Music package"
    package = args.music.resolve()
    meta = json.loads((package / "package.json").read_text())
    assert meta["name"] == "vapor-music" and meta["version"] == "2.15.0"

    def session(vapor, home, env, *rest):
        env = dict(env, FIXTURE_NODE=node, FIXTURE_MUSIC_PACKAGE=str(package),
                   FIXTURE_MUSIC_SCENE=str(ROOT / "music-takes.mjs"))
        return replay(vapor, home, env, *rest)

    with tempfile.TemporaryDirectory(prefix="music-session-") as tmp:
        HOST["exercise"](args.binaries.resolve(), Path(tmp).resolve(), None, False, steering=session)


if __name__ == "__main__":
    main()
