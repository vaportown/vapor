# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Observe agy's session-only status line before sending any input to the terminal."""
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import shlex
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time

# agy can deliver signed-out and partially populated frames during startup.
# Keep only the login and bounded quota fields from one authenticated frame.
CALLBACK = """
import json, os, re, sys, tempfile
try:
    data = sys.stdin.buffer.read(65537)
    if len(data) > 65536:
        raise ValueError()

    def unique(pairs):
        result = dict(pairs)
        if len(pairs) != len(result):
            raise ValueError()
        return result

    frame = json.loads(data, object_pairs_hook=unique)
    if frame.get("status", "SUCCESS") != "SUCCESS" or frame.get("error"):
        raise ValueError()
    email = frame.get('email')
    quota = frame.get('quota')
    if not (isinstance(quota, dict) and quota and isinstance(email, str) and
            len(email) <= 254 and re.fullmatch(r"[a-zA-Z0-9_.+%-]+@[a-zA-Z0-9.-]+", email)):
        raise ValueError()
    plan = frame.get('plan_tier')
    if not isinstance(plan, str) or not re.fullmatch(r"[a-zA-Z0-9 ()_.-]{1,79}", plan):
        plan = None
    if any(frame.get(key, plan) != plan for key in ("plan", "planTier")):
        plan = None
    login = dict(email=email, plan=plan)
    # Partial frames still identify a login for display. Only complete,
    # enabled fractional buckets can be compared to the usage command.
    windows = {}
    for name, bucket in quota.items():
        if name not in ("gemini-5h", "gemini-weekly", "3p-5h", "3p-weekly"):
            break
        if not isinstance(bucket, dict) or bucket.get("disabled", False) is not False:
            break
        window = name.rsplit("-", 1)[1]
        if (bucket.get("window", window) != window or bucket.get("id", name) != name
                or any(key in bucket for key in ("remainingFraction", "resetTime", "used_fraction"))):
            break
        fraction, reset = bucket.get("remaining_fraction"), bucket.get("reset_time")
        if ("remaining_amount" in bucket or type(fraction) not in (int, float)
                or not 0 <= fraction <= 1 or not isinstance(reset, str) or not 1 <= len(reset) <= 40):
            break
        windows[name] = dict(remaining_fraction=fraction, reset_time=reset)
    else:
        if plan and "gemini-5h" in windows and "gemini-weekly" in windows and len(windows) in (2, 4):
            login["quota"] = windows
    target = sys.argv[1]
    with tempfile.NamedTemporaryFile(dir=os.path.dirname(target), delete=False, mode='w') as out:
        json.dump(login, out)
    os.replace(out.name, target)
except (OSError, ValueError, AttributeError, RecursionError):
    # A failed or signed-out frame invalidates an earlier partial login.
    # Nothing from it may activate a different account.
    try:
        os.unlink(sys.argv[1])
    except FileNotFoundError:
        pass
"""


class SessionStillRunning(RuntimeError):
    """The collector could not reap its own subprocess within the deadline."""


def close_session(child, master):
    try:
        if child is None or child.poll() is not None:
            return
        try:
            os.killpg(child.pid, signal.SIGTERM)
            # AGY saves its local state after the last status frame.
            child.wait(timeout=5)
            return
        except subprocess.TimeoutExpired:
            may_escalate = True
        except (PermissionError, ProcessLookupError):
            may_escalate = False
    finally:
        os.close(master)

    try:
        # Dropping our terminal can finish an already-draining session.
        child.wait(timeout=1)
        return
    except subprocess.TimeoutExpired:
        if may_escalate:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except (PermissionError, ProcessLookupError):
                pass
    try:
        # A denied signal can race a normal exit. Only the wait proves exit.
        child.wait(timeout=2)
    except subprocess.TimeoutExpired:
        raise SessionStillRunning() from None


def observe(binary, wait_for_meter=False):
    # A new private working directory has no project settings or trusted tools.
    with tempfile.TemporaryDirectory(prefix="vapor-agy-") as directory:
        result = Path(directory) / "login"
        command = shlex.join([sys.executable, "-I", "-c", CALLBACK, str(result)])
        settings = json.dumps({"statusLine": {"enabled": True, "type": "command", "command": command}})
        env = {key: os.environ[key] for key in (
            "HOME", "PATH", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "TMPDIR",
            "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "XDG_CONFIG_HOME", "XDG_STATE_HOME",
            "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
            "http_proxy", "https_proxy", "all_proxy", "no_proxy",
        ) if key in os.environ}
        env.update(TERM="xterm-256color", AGY_CLI_DISABLE_AUTO_UPDATE="true")
        master, slave = pty.openpty()
        child = None
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 100, 0, 0))
            child = subprocess.Popen([binary, "--settings", settings], cwd=directory, env=env,
                                     stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
            os.close(slave)
            slave = None
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline and child.poll() is None:
                try:
                    login = json.loads(result.read_text())
                except FileNotFoundError:
                    login = None
                # Startup may report the plan before both quota windows.
                # Wait for one full frame without combining different logins.
                if login and login["plan"] and (not wait_for_meter or "quota" in login):
                    return login
                if select.select([master], [], [], 0.1)[0]:
                    try:
                        if not os.read(master, 65536):
                            break
                    except OSError as error:
                        if error.errno != errno.EIO:
                            raise
                        break
            try:
                return json.loads(result.read_text())
            except FileNotFoundError:
                return None
        finally:
            if slave is not None:
                os.close(slave)
            close_session(child, master)


if __name__ == "__main__":
    try:
        print(json.dumps(observe(sys.argv[1], sys.argv[2:] == ["--meter"])))
    except SessionStillRunning:
        sys.exit(3)
    except (ValueError, OSError):
        sys.exit(1)
