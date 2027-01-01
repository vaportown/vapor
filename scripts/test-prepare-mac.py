#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise the Mac build inputs without a network connection or a Swift compiler."""
import os
from pathlib import Path
import select
import signal
import subprocess
import tempfile

script = Path(__file__).resolve().with_name("prepare-mac.sh")
stub = r"""
set -eu
if [ "$fault" = stop ]; then
  # Keep a descendant of each build alive until its process group stops.
  bash -c 'printf x >&"$ready"; read -r answer <&"$gate"'
fi
[ "$fault" != "$0" ]
if [ "$0" = scripts/setup-blood.sh ]; then
  echo BLOOD_OFFLINE=1 >> "$GITHUB_ENV"
else
  printf '%s' "$0" > "$1"
  if [ "$0" = scripts/build-guide.sh ]; then printf '%s' "$edit" >> "$1"; fi
fi
"""


def cancel(env, sig):
    events, ready = os.pipe()
    gate, release = os.pipe()

    def event():
        assert select.select([events], [], [], 10)[0], "a build did not start or stop"
        return os.read(events, 1)

    with subprocess.Popen(["bash", script], cwd=env["HOME"], start_new_session=True, pass_fds=(ready, gate),
                          stderr=subprocess.DEVNULL,
                          env=dict(env, fault="stop", ready=str(ready), gate=str(gate))) as proc:
        os.close(ready)
        os.close(gate)
        try:
            assert event() == event() == b"x"  # Both builds are running together.
            proc.send_signal(sig)
            assert proc.wait(timeout=10) != 0
            assert event() == b""
        finally:
            os.close(release)
            os.close(events)
            if proc.poll() is None:
                proc.kill()


with tempfile.TemporaryDirectory(prefix="mac inputs ") as folder:
    root = Path(folder)
    (root / "scripts").mkdir()
    scripts = ["scripts/build-voice.sh", "scripts/build-guide.sh", "scripts/setup-blood.sh"]
    for name in scripts:
        (root / name).write_text(stub)
    output = root / "env"
    env = dict(HOME=folder, PATH=os.environ["PATH"], RUNNER_TEMP=folder, GITHUB_ENV=str(output),
               BUILD="mac-rest", GITHUB_EVENT_NAME="pull_request", GITHUB_REF="refs/pull/1/merge",
               fault="", edit="")
    voice, guide = root / "vapor-voice", root / "vapor-guide"
    target = root / "target"

    def run(**options):
        output.write_text("")
        result = subprocess.run(["bash", script], cwd=root, env={**env, **options}, timeout=10,
                                stdout=subprocess.DEVNULL)
        if options.get("fault"):
            assert result.returncode and "VAPOR_" not in output.read_text()
        else:
            assert result.returncode == 0
            assert output.read_text().splitlines() == [
                "BLOOD_OFFLINE=1", f"VAPOR_VOICE={voice}", f"VAPOR_GUIDE={guide}"]

    run(BUILD="", GITHUB_EVENT_NAME="push", GITHUB_REF="refs/tags/v1")
    run()
    assert not target.exists()
    run(GITHUB_EVENT_NAME="push", GITHUB_REF="refs/heads/main")
    (target / ".saved-from").write_text("a" * 40 + "\n")
    saved_voice, saved_guide = target / ".ci-vapor-voice", target / ".ci-vapor-guide"
    stamp = 1_600_000_000
    for saved, new in ((saved_voice, voice), (saved_guide, guide)):
        assert saved.read_bytes() == new.read_bytes()
        assert saved.stat().st_mtime_ns == new.stat().st_mtime_ns
        os.utime(saved, (stamp, stamp))
    run()
    assert voice.stat().st_mtime == guide.stat().st_mtime == stamp
    run(edit="changed")
    assert voice.stat().st_mtime == stamp < guide.stat().st_mtime
    assert guide.read_bytes() == saved_guide.read_bytes() + b"changed"
    saved_voice.rename(root / "copy")
    saved_voice.symlink_to(root / "copy")
    saved_guide.unlink()
    run()
    assert voice.stat().st_mtime > stamp and guide.stat().st_mtime > stamp
    for name in scripts:
        run(fault=name)
    for interruption in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        cancel(env, interruption)
