# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise Vapor Browser's real pinning client in a disposable enrolled session."""
import argparse
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent
HOST = runpy.run_path(str(ROOT / "test-session-approval.py"))
RECEIPT = ROOT.parent / "crates/vapor-tui/tests/documents/browser-panel.json"

CHILD = r"""
import json, os, subprocess, sys, time
from pathlib import Path
home = Path.home()
assert os.environ["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")
assert os.environ.get("VAPOR_SESSION_ID")
until = time.monotonic() + 16
while not (home / "subject").is_file():
    assert time.monotonic() < until
    time.sleep(.05)
os.environ["PATH"] = str(home / "bin") + os.pathsep + os.defpath
with (home / "error").open("x") as errors:
    context = json.loads(subprocess.check_output(
        [home / "bin/vapor", "panel", "context"], timeout=6, stderr=errors))
    assert context["session_id"] == os.environ["VAPOR_SESSION_ID"]
    assert context["panel"]["id"] == (home / "subject").read_text()
    assert context["panel"]["kind"] == "session" and "mission_panel" not in context
    result = subprocess.run([home / "pin"], timeout=51,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=errors)
(home / "pending").write_text("ok" if result.returncode == 0 else "failed")
(home / "pending").rename(home / "result")
time.sleep(8)
"""


# spec[verify view.browser.pin]
def replay(vapor, home, env, account, frame, request, running, person):
    assert env["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")
    assert request("/v1/accounts", account)[0] // 100 == 2
    (home / "bin/vapor").symlink_to(vapor)
    fixture = Path(env["VAPOR_CLAUDE_BIN"])
    fixture.write_text(f"#!{sys.executable}\n" + CHILD)
    with HOST["process"]([vapor, "claude", "--no-primer", "--approvals", "off"], home / "project", env) as wrapper:
        session = HOST["wait_for"](lambda: running(wrapper.pid), "the Browser session did not enroll")
        (home / "subject").write_text(session["id"])
        ready = home / "result"
        HOST["wait_for"](ready.is_file, "the Browser pin did not finish", 78)
        assert ready.read_text() == "ok", "the Swift Browser client rejected the fixture"
        assert running(wrapper.pid)["id"] == session["id"]
        assert json.loads((home / "response.json").read_text()) == json.loads(RECEIPT.read_text())
    print("The enrolled Browser pin kept Forum and Links after a conflict. "
          "A stale reply and another session were refused. A manual unpin stayed in place.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binaries", type=Path, default=os.environ.get("VAPOR_TERMINAL_BINARIES", "target/debug"))
    parser.add_argument("--module", type=Path, default=os.environ.get("VAPOR_BROWSER_CORE"))
    options = parser.parse_args()
    if options.module is None:
        parser.error("Set VAPOR_BROWSER_CORE to the built module and library directory")
    module = options.module.resolve()
    archive = module / "libVaporBrowserCore.a"
    if not archive.is_file() or not (module / "VaporBrowserCore.swiftmodule").exists():
        parser.error("Supply libVaporBrowserCore.a and VaporBrowserCore.swiftmodule from one build")
    with tempfile.TemporaryDirectory(prefix="browser-pin-") as directory:
        home = Path(directory).resolve()
        # Use one canonical module cache across both compiler frontends.
        compiler_env = dict(os.environ, CLANG_MODULE_CACHE_PATH=str(home / "modules"))
        subprocess.run(["xcrun", "swiftc", "-module-cache-path", home / "modules", "-I", module, archive,
                        ROOT / "test-browser-panel.swift", "-o", home / "pin"],
                       check=True, timeout=130, env=compiler_env)
        HOST["exercise"](options.binaries.resolve(), home, None, False, steering=replay)


if __name__ == "__main__":
    main()
