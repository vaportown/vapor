# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise the Linux host on a private X server, with no service or account."""

import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
host = runpy.run_path(str(ROOT / "crates/vapor/src/command/desktop.py"), run_name="desktop")
GLib = host["GLib"]
Desktop = host["Desktop"]


def journey(command, steps):
    app = Desktop(command)
    result = []
    last = [""]
    ready = [0]
    original = []

    def poll():
        try:
            if app.failure:
                raise AssertionError(app.failure)
            if not app.pid:
                return True
            if not original:
                original.append((app.pid, app.terminal))
            assert original[0] == (app.pid, app.terminal), "The resize started a new terminal"
            last[0] = app.terminal.get_text_format(host["Vte"].Format.TEXT) or ""
            expected, step = steps[0][:2]
            if callable(expected):
                if not expected(app, last[0]):
                    return True
            elif expected not in last[0]:
                return True
            if len(steps[0]) == 3:
                if not ready[0]:
                    ready[0] = GLib.get_monotonic_time() + 1000 * steps[0][2]
                if GLib.get_monotonic_time() < ready[0]:
                    return True
                ready[0] = 0
            steps.pop(0)
            step(app)
            if not steps:
                result.append("done")
                return False
            return True
        except Exception as error:
            result.append(str(error))
            app.quit()
            return False

    def fail():
        result.append("No response from the window")
        app.quit()
        return False

    GLib.timeout_add(35, poll)
    timer = GLib.timeout_add_seconds(20, fail)
    status = app.run(["vapor"])
    if result == ["done"]:
        GLib.source_remove(timer)
    assert not steps and result == ["done"] and status == 0 and not app.failure, (
        result,
        steps[0][0] if steps else "",
        last[0][-220:],
        app.failure,
    )


def ask_clipboard(found):
    def heard(clipboard, result):
        try:
            found.append(clipboard.read_text_finish(result))
        except GLib.Error:
            found.append(None)

    host["Gdk"].Display.get_default().get_clipboard().read_text_async(None, heard)


def copied(words):
    """Wait until a program that pastes would get exactly these words."""
    found = []

    def there(app, _):
        ask_clipboard(found)
        return found[-1:] == [words]

    return there


def check_host():
    # [screen.fast] A setting changes twice without adding any bytes to input.
    # [screen.select] A copy reaches the clipboard, also right before the screen ends.
    os.environ.pop("VAPOR_REDUCE_MOTION", None)
    child = """
import os, stat, tty
tty.setraw(0)
pipe = os.fstat(63)
assert stat.S_ISFIFO(pipe.st_mode) and not os.get_blocking(63)
assert os.environ["VAPOR_DESKTOP_MOTION_PIPE"] == f"{pipe.st_dev}:{pipe.st_ino}"
assert os.environ["VAPOR_DESKTOP_REDUCE_MOTION"] in ("0", "1")
copies = os.fstat(62)
assert stat.S_ISFIFO(copies.st_mode) and os.get_blocking(62)
assert os.environ["VAPOR_DESKTOP_COPY_PIPE"] == f"{copies.st_dev}:{copies.st_ino}"
print('ready', flush=True)
for code, name in [(15, 'review'), (6, 'search'), (113, 'done')]:
    if os.read(0, 1) != bytes([code]):
        raise SystemExit(3)
    if code == 15:
        assert os.read(63, 128).endswith(b"1")
        os.write(62, b"first\\0" + 100000 * "ö".encode() + b"\\0rest")
    if code == 6:
        assert os.read(63, 128) == b"0"
    print(name, flush=True)
os.write(62, b" of it\\0")
"""

    def reduce(app):
        settings = app.terminal.get_settings()
        if app.motion.has_preference:
            settings.set_property("gtk-interface-reduced-motion", host["Gtk"].ReducedMotion.NO_PREFERENCE)
        settings.set_property("gtk-enable-animations", True)
        settings.set_property("gtk-enable-animations", False)
        app.preview.emit("clicked")

    def restore_motion(app):
        app.terminal.get_settings().set_property("gtk-enable-animations", True)
        app.search.emit("clicked")

    journey(
        [sys.executable, "-I", "-c", child],
        [
            ("ready", reduce),
            ("review", lambda app: None),
            (copied(100000 * "ö"), restore_motion),
            ("search", lambda app: app.send(b"q")),
        ],
    )
    found = []
    ask_clipboard(found)
    GLib.timeout_add_seconds(5, lambda: found.append("no answer"))
    while not found:
        GLib.MainContext.default().iteration(True)
    assert found == ["rest of it"], found


# [screen.widths] [screen.guard]
def check_screen(binary):
    os.environ["VAPOR_REDUCE_MOTION"] = "1"
    os.environ["VAPOR_HOME_TEST_ROLE"] = "busy"
    home = Path(os.environ["HOME"])
    os.environ["VAPOR_HOME_TEST_SAVED"] = str(home / "screen")
    saved = home / "session-layout"

    def narrow(app, text):
        return 40 <= app.terminal.get_column_count() < 92 and "PR checks" in text

    def wide(app, text):
        return app.terminal.get_column_count() >= 92 and "draft 123" in text

    def applied(app, text):
        return saved.exists() and saved.read_text() == "checks" and "draft 123" in text

    def reopen(app):
        assert not saved.exists(), "Cancel saved a preference"
        app.preview.emit("clicked")

    journey(
        [binary, "--exact", "the_program_in_the_terminal", "--nocapture"],
        [
            ("Allow once", lambda app: app.send(b"draft 123")),
            ("draft 123", lambda app: app.preview.emit("clicked")),
            ("PR checks", lambda app: app.window.set_default_size(566, 595)),
            (narrow, lambda app: app.send(b"\t")),
            ("Before  ", lambda app: app.send(b"\x1b[B")),
            (lambda app, text: "target · " in text.lower(), lambda app: app.send(b"\t")),
            ("After  ", lambda app: app.send(b"\t")),
            ("PR checks", lambda app: app.send(b"\x1b")),
            ("draft 123", lambda app: app.window.set_default_size(1104, 740)),
            (wide, reopen),
            # Wait past the screen's 400 ms guard before accepting a new row.
            ("Enter apply", lambda app: app.send(b"\r"), 600),
            # [screen.select] Ctrl+A twice, and Ctrl+C.
            (applied, lambda app: app.send(b"\x01\x01\x03")),
            (copied("draft 123"), lambda app: app.send(b"\x03\x03")),
            ("again to quit", lambda app: app.send(b"\x03")),
        ],
    )
    # A fresh process must read the preference. Restore it through the same controls.
    subprocess.run(
        [sys.executable, "-I", __file__, "--restore", binary],
        check=True,
    )
    assert saved.read_text() == "default"


def restore(binary):
    def restored(app, text):
        saved = Path(os.environ["HOME"]) / "session-layout"
        return saved.read_text() == "default" and "Allow once" in text

    journey(
        [binary, "--exact", "the_program_in_the_terminal", "--nocapture"],
        [
            ("Allow once", lambda app: app.preview.emit("clicked")),
            ("In use   PR checks", lambda app: app.send(b"\r"), 600),
            (restored, lambda app: app.send(b"\x03")),
            ("again to quit", lambda app: app.send(b"\x03")),
        ],
    )


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--restore":
        restore(sys.argv[2])
        sys.exit(0)
    with tempfile.TemporaryDirectory() as home:
        os.environ["HOME"] = home
        if len(sys.argv) > 1:
            check_screen(str(Path(sys.argv[1]).resolve()))
        else:
            check_host()
    print("Vapor desktop journey passed.")
