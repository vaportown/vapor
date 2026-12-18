# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Publish a session app proposal and verify which writer can replace it."""
import argparse
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

SCRIPT = Path(__file__).resolve()
HOST = runpy.run_path(str(SCRIPT.with_name("test-session-approval.py")))
TAB = json.loads((SCRIPT.parents[1] / "crates/vapor-tui/tests/documents/app-proposal.json").read_text())
# The terminal replay checks the private SQLite installation. This host test
# uses an opaque stand-in for its local ID and never opens the app library.
INSTALLATION = "ba0123456789abcdef0123456789abcd"


def panel(edit=None, *, reject=False):
    args = [os.environ["FIXTURE_CLI"], "panel", "read" if edit is None else "set"]
    if edit is not None:
        args.append("--json-stdin")
    result = subprocess.run(args, capture_output=True, timeout=7,
                            input=b"" if edit is None else json.dumps(edit).encode())
    if reject:
        assert result.returncode and not result.stdout, "the session changed a protected app reference"
        return None
    assert result.returncode == 0
    return json.loads(result.stdout)


def replace(page, **edits):
    return dict(page, tabs=[*page["tabs"][:-1], dict(page["tabs"][-1], **edits)])


def author(home):
    assert os.environ.get("VAPOR_SESSION_ID")
    assert os.environ["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")
    HOST["wait_for"]((home / "task").is_file, "missing synthetic subject")
    current = panel()
    assert current["id"] == (home / "task").read_text() and current["kind"] == "session"
    offer = dict(current, tabs=[*current["tabs"], TAB], focus=TAB["id"])
    for target in ("draft-v1.bad", "legacy-design", INSTALLATION):
        panel(replace(offer, target=target), reject=True)
    panel(dict(offer, id="wrong-task"), reject=True)
    offered = panel(offer)
    assert panel(offer) == offered and offered["tabs"] == offer["tabs"]
    panel(replace(offered, target=INSTALLATION, title="Custom app"), reject=True)
    assert panel() == offered
    (home / "pending").write_text(json.dumps(offered))
    (home / "pending").rename(home / "offered")
    HOST["wait_for"]((home / "saved").is_file, "missing local edit")
    saved = panel()
    assert saved["tabs"][-1]["target"] == INSTALLATION
    panel(replace(saved, target="0" * 32), reject=True)
    changed = panel(replace(saved, title="Read later", pinned=False))
    assert changed["tabs"][-1]["target"] == INSTALLATION
    assert changed["tabs"][-1]["title"] == "Read later" and not changed["tabs"][-1]["pinned"]


def child():
    if not os.isatty(0) or any(a in ("auth", "--print", "--version", "-p") for a in sys.argv[1:]):
        return
    home = Path.home()
    try:
        author(home)
    except Exception:
        import traceback
        (home / "error").write_text(traceback.format_exc()[-680:])
    else:
        (home / "done").touch()
    HOST["wait_for"]((home / "stop").is_file, "host did not complete", 25)


def replay(vapor, home, env, account, frame, request, running, person):
    assert env["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")
    assert request("/v1/accounts", account)[0] // 100 == 2
    fixture = Path(env["VAPOR_CLAUDE_BIN"])
    fixture.write_text(f"#!{sys.executable}\nimport runpy\nrunpy.run_path({str(SCRIPT)!r})['child']()\n")

    def wait(name):
        fail = home / "error"
        HOST["wait_for"](lambda: fail.is_file() or (home / name).is_file(), "author did not finish", 60)
        assert not fail.is_file(), fail.read_text()

    with HOST["process"]([vapor, "claude", "--no-primer", "--approvals", "off"], home / "project", env) as wrapper:
        task = HOST["wait_for"](lambda: running(wrapper.pid), "missing synthetic wrapper")
        (home / "pending-task").write_text(task["id"])
        (home / "pending-task").rename(home / "task")
        wait("offered")
        offered = json.loads((home / "offered").read_text())
        accepted = replace(offered, title="Custom app", target=INSTALLATION)
        assert request("/v1/panel/set", dict(accepted, revision=0), True)[0] == 409
        assert request("/v1/panel/set", dict(accepted, focus="forum"), True)[0] == 403
        status, saved = request("/v1/panel/set", accepted, True)
        assert status == 200 and saved == dict(accepted, revision=offered["revision"] + 1)
        assert request("/v1/panel/set", accepted, True) == (200, saved)
        (home / "saved").touch()
        wait("done")
        assert running(wrapper.pid)["id"] == task["id"]
        (home / "stop").touch()
    print("The enrolled session proposed Reading and preserved the person's installation. "
          "The host rejected another session, stale edits, and installation substitution.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binaries", type=Path, default=os.environ.get("VAPOR_TERMINAL_BINARIES", "target/debug"))
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="app-") as directory:
        HOST["exercise"](options.binaries.resolve(), Path(directory).resolve(), None, False, steering=replay)


if __name__ == "__main__":
    main()
