# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise the Linux host on an isolated display, with no service or account."""

from collections import deque
from ctypes import CDLL, c_char_p, c_ulong, c_void_p
import faulthandler
import os
from pathlib import Path
import runpy
import signal
import subprocess
import sys
import tempfile
import traceback
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]
THIS = [sys.executable, "-I", __file__]
# Keep an accessible tree for the native checks, even on a private display
# without a running accessibility bus. A dedicated AT-SPI test can supply one.
if sys.argv[1:2] and sys.argv[1].startswith("--native") and os.getenv("GTK_A11Y", "none") == "none":
    os.environ["GTK_A11Y"] = "test"
host = runpy.run_path(str(ROOT / "crates/vapor/src/command/desktop.py"), run_name="desktop")
GLib = host["GLib"]
Vte = host["Vte"]
Desktop = host["Desktop"]
# More than X11 hands over at once.
LONG = 150_000 * "€"


def journey(command, steps):
    app = Desktop(command)
    # A timeout should identify the last acknowledged transition. Record
    # operation names and counters only, never text or clipboard contents.
    recent = deque(maxlen=16)
    send = app.home.write
    incoming = app.home.channel.receive

    def write(number, intent):
        if number:
            recent.append((number, intent["op"], intent.get("frame"), intent.get("active"),
                           app.window.get_mapped(), app.home.covered(), bool(app.home.review_key)))
        send(number, intent)

    def receive(packet):
        if packet:
            view = packet.get("overview") or {}
            recent.append(("ack", packet["ack"], packet["frame"], view.get("filter"), packet.get("error")))
        incoming(packet)

    app.home.write = write
    app.home.channel.receive = receive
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
            last[0] = app.terminal.get_text_format(Vte.Format.TEXT) or ""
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
            # A mapped window can still be waiting for its first paint.
            # Recheck the current step without consuming it or acting twice.
            capture = getattr(step, "checkpoint", None)
            if capture and not native_checkpoint(app, capture):
                return True
            ready[0] = 0
            steps.pop(0)
            step(app)
            if not steps:
                result.append("done")
                return False
            return True
        except Exception as error:
            traceback.print_exc()
            result.append(str(error))
            app.quit()
            return False

    def fail():
        result.append("No response from the window")
        left = f"{len(steps)} steps left, next {steps[0][0]}" if steps else "no steps left"
        if steps and (name := getattr(steps[0][1], "checkpoint", None)):
            left += f", waiting for {name}"
        print(f"{result[-1]}, {left}:\n{last[0][-220:]}", file=sys.stderr, flush=True)
        home = app.home
        if home.view and home.root:
            print("active", app.window.is_active(), "visible", home.visible, "frame", home.packet["frame"],
                  "review", bool(home.review_key), "mapped", home.reader.get_mapped(),
                  "menu", [p.get_visible() for p in home.popovers], "area", home.review_area(),
                  "filter", home.view.get("filter"), "current", home.current_results(),
                  "pending", [i["op"] for i in [home.waiting, *home.queue] if i], file=sys.stderr, flush=True)
            print("Last transitions", list(recent), file=sys.stderr, flush=True)
        app.quit()
        return False

    GLib.timeout_add(35, poll)
    timer = GLib.timeout_add_seconds(20, fail)
    # A window that hangs doesn't get to that timer.
    faulthandler.dump_traceback_later(40, exit=True)
    status = app.run([app.get_application_id()])
    faulthandler.cancel_dump_traceback_later()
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


def clipboard():
    """What the clipboard has. A long text takes a while, so only one read goes on at a time."""
    found, last = [None], []

    def look():
        if found:
            last[:] = [found.pop()]
            ask_clipboard(found)
        return last[0]

    return look


def copied(words):
    """Wait until the clipboard has exactly these words."""
    look = clipboard()
    return lambda *_: look() == words


def pasted(words):
    """Wait until another program would paste exactly these words."""
    tries = []

    def there(*_):
        if tries and tries[0][0].poll() is None:
            return False
        if tries:
            program, output = tries.pop()
            output.seek(0)
            if program.returncode == 0 and output.read().decode() == words:
                return True
        output = tempfile.TemporaryFile()
        tries.append((subprocess.Popen([*THIS, "--paste"], stdout=output), output))
        return False

    return there


def paste():
    """What a program that copied nothing gets from the clipboard."""
    signal.alarm(5)
    host["Gtk"].init()
    found = []
    while not any(found):
        # At first it doesn't know yet what the clipboard has.
        asked = len(found)
        ask_clipboard(found)
        while len(found) == asked:
            GLib.MainContext.default().iteration(True)
    sys.stdout.buffer.write(found[-1].encode())


def slow_manager():
    """A clipboard manager on X11 that keeps a closing program waiting until its own input ends."""
    signal.alarm(30)
    x11 = CDLL("libX11.so.6")
    pointer, number = c_void_p, c_ulong
    for name, result, *arguments in (
        ("XOpenDisplay", pointer, c_char_p),
        ("XDefaultRootWindow", number, pointer),
        ("XCreateSimpleWindow", number, pointer, *8 * [number]),
        ("XInternAtom", number, pointer, c_char_p, number),
        ("XSetSelectionOwner", number, pointer, *3 * [number]),
        ("XNextEvent", number, pointer, pointer),
        ("XSendEvent", number, pointer, *3 * [number], pointer),
        ("XSync", number, pointer, number),
    ):
        getattr(x11, name).restype = result
        getattr(x11, name).argtypes = arguments
    display = x11.XOpenDisplay(None)
    root = x11.XDefaultRootWindow(display)
    window = x11.XCreateSimpleWindow(display, root, 0, 0, 1, 1, 0, 0, 0)
    manager = x11.XInternAtom(display, b"CLIPBOARD_MANAGER", 0)
    x11.XSetSelectionOwner(display, manager, window, 0)
    x11.XSync(display, 0)
    print("ready", flush=True)
    event = (number * 24)()
    # The kind of an event is the lower half of its first number. 30 is a request.
    while event[0] & 0xFFFFFFFF != 30:
        x11.XNextEvent(display, event)
    print("asked", flush=True)
    sys.stdin.read()
    asks, selection, target, _, time = event[5:10]
    answer = (number * 24)(31, 0, 0, display, asks, selection, target, 0, time)
    x11.XSendEvent(display, asks, 0, 0, answer)
    x11.XSync(display, 0)


# [queue.first] The compact reader can have no visible session rows
# both before and after a menu covers it. Only the reader shows the request.
def check_request_receipts():
    sent = []
    pane = SimpleNamespace(get_mapped=lambda: True, get_height=lambda: 160)
    home = SimpleNamespace(
        visible=True, root=pane, transcript=pane, sidebar=SimpleNamespace(get_mapped=lambda: False),
        view={"connected": True, "reveal": 0}, packet={"frame": 20}, receipt=None,
        reading_session=lambda: None, write=lambda ident, message: sent.append(message),
    )
    for covered in (True, False, False, True):
        home.covered = lambda: covered
        host["Overview"].report(home)
    assert [m.get("request") for m in sent] == [None, 0, None]
    assert all(m["op"] == "presented" and m["frame"] == 20 and not m["rows"] for m in sent)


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
assert stat.S_ISFIFO(copies.st_mode) and not os.get_blocking(62)
assert os.environ["VAPOR_DESKTOP_COPY_PIPE"] == f"{copies.st_dev}:{copies.st_ino}"
os.set_blocking(62, True)
print('ready', flush=True)
for code, name in [(6, 'search'), (27, 'closed'), (113, 'done')]:
    if os.read(0, 1) != bytes([code]):
        raise SystemExit(3)
    if code == 6:
        assert os.read(63, 128).endswith(b"1")
        text = memoryview(b"first\\0" + 150_000 * "€".encode() + b"\\0rest")
        while text:
            text = text[os.write(62, text):]
    if code == 27:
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
        app.search.emit("clicked")

    def restore_motion(app):
        app.terminal.get_settings().set_property("gtk-enable-animations", True)
        app.send(b"\x1b")

    def ctrl_shift_c(app):
        types = host["Gdk"].ModifierType
        both = types.CONTROL_MASK | types.SHIFT_MASK
        assert app.shortcut(None, host["Gdk"].KEY_C, 0, both)

    def select_all(app):
        app.terminal.select_all()
        ctrl_shift_c(app)

    look = clipboard()

    def selected(app, _):
        words = app.terminal.get_text_selected(Vte.Format.TEXT) or ""
        return look() == words and "search" in words

    def copy_and_close(app):
        """Only the last whole text counts, and closing the pipe loses none."""
        app.terminal.unselect_all()
        copies = host["DesktopCopies"](app.terminal)
        _, (writer,), _ = copies.prepare()
        os.write(writer, b"an earlier one\0the last one\0half of")
        os.close(writer)
        copies.close()

    manager = subprocess.Popen(
        [*THIS, "--manager"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    )
    assert manager.stdout.readline() == "ready\n"
    closing = []

    def quit_slowly(app):
        """While a clipboard manager takes its time, the window is gone and a new one can open."""

        def look():
            if app.copies.reader is not None:
                return True
            owned = app.get_dbus_connection().call_sync(
                "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "NameHasOwner", GLib.Variant("(s)", (app.get_application_id(),)),
                None, 0, 1000, None,
            )
            closing.append((app.window.get_visible(), *owned.unpack()))
            manager.stdin.close()
            return False

        def launch(app):
            """Another launch finds this window in the moment in which it closes."""
            app.get_dbus_connection().call(
                app.get_application_id(), app.get_dbus_object_path(), "org.gtk.Application",
                "Activate", GLib.Variant("(a{sv})", ({},)), None, 0, 1000, None, None,
            )

        app.connect("shutdown", launch)
        GLib.timeout_add(35, look)
        app.send(b"q")

    journey(
        [sys.executable, "-I", "-c", child],
        [
            ("ready", reduce),
            ("search", lambda app: None),
            (copied(LONG), lambda app: None),
            (pasted(LONG), ctrl_shift_c),
            # Nothing is selected, so what was copied stays.
            (copied(LONG), select_all),
            (selected, copy_and_close),
            (copied("the last one"), restore_motion),
            ("closed", quit_slowly),
        ],
    )
    assert closing == [(False, False)], closing
    assert manager.stdout.read() == "asked\n" and manager.wait(5) == 0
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
    preference = home / "session-layout"
    preference.write_text("checks")

    def narrow(app, text):
        return 40 <= app.terminal.get_column_count() < 92 and "Find in titles" in text

    def wide(app, text):
        return app.terminal.get_column_count() >= 92 and "draft 123" in text

    journey(
        [binary, "--exact", "the_program_in_the_terminal", "--nocapture"],
        [
            ("Allow once", lambda app: app.send(b"draft 123")),
            ("draft 123", lambda app: app.search.emit("clicked")),
            ("Find in titles", lambda app: app.window.set_default_size(566, 595)),
            (narrow, lambda app: app.send(b"flaky")),
            (lambda _, text: "Find in titles" not in text and "flaky upload" in text,
             lambda app: app.send(b"\x1b")),
            ("Find in titles", lambda app: app.send(b"\x1b")),
            ("draft 123", lambda app: app.window.set_default_size(1104, 740)),
            # [screen.select] Ctrl+A twice, and Ctrl+C.
            (wide, lambda app: app.send(b"\x01\x01\x03")),
            (copied("draft 123"), lambda app: app.send(b"\x03\x03")),
            ("again to quit", lambda app: app.send(b"\x03")),
        ],
    )
    # Starting another process must leave the old preference alone.
    subprocess.run([*THIS, "--reopen", binary], check=True)
    assert preference.read_text() == "checks"
    subprocess.run([*THIS, "--long-request", binary], check=True)


# [queue.show-all] [screen.guard] Move from the first page to its answers and back.
def long_request(binary):
    os.environ["VAPOR_HOME_TEST_ROLE"] = "long-request"
    os.environ.pop("VAPOR_HOME_TEST_SAVED", None)
    journey(
        [binary, "--exact", "the_program_in_the_terminal", "--nocapture"],
        [
            ("Allow once", lambda app: app.send(b"\x1b[B")),
            ("↵ read", lambda app: app.send(b"\r"), 600),
            ("▸   Read this line.", lambda app: app.send(b"\x1b[A")),
            ("▸   Allow once", lambda app: app.send(b"\x1b[B")),
            ("▸   Read this line.", lambda app: app.send(b"\x03")),
            ("again to quit", lambda app: app.send(b"\x03")),
        ],
    )


def reopen(binary):
    journey(
        [binary, "--exact", "the_program_in_the_terminal", "--nocapture"],
        [
            ("Allow once", lambda app: app.send(b"\x03")),
            ("again to quit", lambda app: app.send(b"\x03")),
        ],
    )



def check_menu_focus():
    # X11 may transfer focus to a popover just as Home receives a
    # review. A real switch away still has to cancel that review.
    mapped, active, shown = True, True, True
    display = SimpleNamespace(sync=lambda: None)
    window = SimpleNamespace(get_mapped=lambda: mapped, is_active=lambda: active, get_display=lambda: display)
    menu = SimpleNamespace(get_visible=lambda: shown)
    home = host["Overview"](SimpleNamespace(window=window, closing=False))
    home.visible = True
    home.popovers = (menu,)
    home.packet = {"frame": 3}
    home.view = {"review": {"key": "one"}}
    sent, sensitive = [], []
    home.schedule_report = lambda: None
    home.write = lambda _, intent: sent.append(intent)
    home.review = SimpleNamespace(set_sensitive=sensitive.append)

    # Losing and regaining focus with the menu up must not discard
    # a request that is still waiting for its first response.
    active = False
    home.visibility()
    active = True
    home.visibility()
    assert not sent and home.visible, sent
    home.review_key = "one"
    home.exposure = (3, {"height": 350})
    home.pressed = (object(), "old")
    home.menu_visibility(menu)
    assert sent == [dict(op="exposed", frame=3, key="one", area=None)]
    assert home.exposure == (3, None) and sensitive == [False]
    assert home.pressed[1] is None
    home.review_or_restore()
    assert not home.waiting and len(sent) == 1

    def settle():
        # Drive the two main-loop turns explicitly, including focus
        # notifications delivered after the popover has disappeared.
        assert home.visible and home.covered() and home.review_area() is None
        GLib.source_remove(home.menu_release)
        home.sync_menu()
        assert home.visible and home.covered()
        GLib.source_remove(home.menu_release)
        home.finish_menu()

    # Both event orders occur on X11. Losing focus can precede or
    # follow the close signal. Neither sequence should cancel review.
    for early in (True, False):
        shown = True
        home.menu_visibility(menu)
        if early:
            active = False
            home.visibility()
        shown = False
        home.menu_visibility(menu)
        active = False
        home.visibility()
        assert home.visible and not home.waiting, sent
        active = True
        home.visibility()
        settle()
        assert not home.covered() and home.visible and not home.waiting
    assert all(item["op"] == "exposed" and item["area"] is None for item in sent)

    # Closing outside the window, unmapping the parent during a
    # popup, and ordinary deactivation revoke the visible surface.
    for mapped, shown in [(True, True), (False, True), (True, False)]:
        active = False
        home.visibility()
        if mapped and shown:
            assert home.visible
            shown = False
            home.menu_visibility(menu)
            settle()
        assert not home.visible and sent[-1] == dict(op="visible", active=False)
        home.waiting = None
        mapped = active = True
        shown = False
        home.visibility()
        assert home.visible and sent[-1] == dict(op="visible", active=True)
        home.waiting = None


def check_inline_alignment(reader, anchors):
    """The sample choices fit on one line. Their buttons must read on that line."""
    buffer = reader.get_buffer()
    assert anchors
    for _, anchor in anchors:
        pos = buffer.get_iter_at_child_anchor(anchor)
        action = reader.get_iter_location(pos)
        assert pos.backward_char()
        words = reader.get_iter_location(pos)
        center = words.y + words.height / 2
        other = action.y + action.height / 2
        assert action.height > 0 and words.height > 0 and abs(center - other) <= 4, (center, other)


def before_action(name):
    def remember(action):
        action.checkpoint = name
        return action
    return remember


def native_checkpoint(app, name):
    """Render the synthetic test window alone. Nothing reads a display or the clipboard."""
    folder = os.environ.get("VAPOR_GTK_TEST_SNAPSHOTS")
    if not folder:
        return True
    window = app.window
    assert window.get_mapped() and app.home.visible
    width, height = window.get_width(), window.get_height()
    assert 0 < width <= 4096 and 0 < height <= 4096
    gtk = host["Gtk"]
    snapshot = gtk.Snapshot.new()
    gtk.WidgetPaintable.new(window).snapshot(snapshot, width, height)
    node = snapshot.to_node()
    if node is None:
        window.queue_draw()
        return False
    texture = window.get_renderer().render_texture(node, None)
    data = texture.save_to_png_bytes().get_data()
    with (Path(folder) / (name + ".png")).open("xb") as out:
        out.write(data)
    return True


def check_visit_scroll():
    """[screen.select] Reflow on another page and return to the same words."""
    import time
    Gtk = host["Gtk"]
    window = Gtk.Window()
    home = host["Overview"](SimpleNamespace(window=window, stack=Gtk.Stack()))
    home.schedule_report = lambda *_: None
    home.build()
    home.reading.remove(home.transcript)
    window.set_child(home.transcript)

    def wait(until):
        deadline = time.monotonic() + 4
        while not until():
            assert time.monotonic() < deadline, "reader did not settle"
            GLib.MainContext.default().iteration(False)
            time.sleep(.002)

    def show(visit):
        home.view = {
            "visits": {"current": visit}, "controls": {"page": 0 if visit == 1 else 5},
            "selected": None, "style": [21, 15, 16, 13, 14],
            "reader": [{"role": 1, "text": f"Item {i} · " + "wider words in this example " * 4, "gap": 6}
                       for i in range(100 if visit == 1 else 1)],
        }
        home.render_reader()

    try:
        window.set_default_size(670, 333)
        show(1)
        window.present()
        scroll = home.transcript.get_vadjustment()
        wait(lambda: home.reader.get_width() >= 650 and scroll.get_upper() > 3000)
        scroll.set_value(1350)
        _, anchor = home.reader.get_iter_at_location(home.reader.get_left_margin(), home.reader.get_visible_rect().y + 1)
        offset = anchor.get_offset()
        inset = scroll.get_value() - home.reader.get_iter_location(anchor).y
        assert offset > 500
        show(2)
        window.set_default_size(355, 333)
        wait(lambda: 300 < home.reader.get_width() < 401 and scroll.get_value() == 0)
        show(1)
        start = home.reader.get_buffer().get_iter_at_offset(offset)
        wait(lambda: scroll.get_value() > 1500 and
             abs(scroll.get_value() - home.reader.get_iter_location(start).y - inset) < 3)
        # Cancelling Find can update navigation during teardown. Do not
        # re-enable the toolbar over the terminal using the retired view.
        home.app.overview = Gtk.Button()
        home.app.terminal = Gtk.TextView()
        home.app.stack.add_named(home.app.terminal, "terminal")
        home.visit_bar = Gtk.Box()
        home.packet = {"epoch": "a", "frame": 3}
        home.view.update(connected=True, draft={"editable": True}, visits={"current": 1, "back": 2})
        home.sync_visits()
        assert home.visit_bar.get_first_child().get_sensitive()
        home.reader_find.bar.set_visible(True)
        home.reader_find.field.get_delegate().emit("preedit-changed", "あ")
        home.disconnect()
        assert not home.visit_bar.get_visible() and home.visit_source is None
    finally:
        Gtk.StyleContext.remove_provider_for_display(window.get_display(), home.style)
        window.destroy()
        home.close()


def native(binary, role="history"):
    """[screen.select] [screen.guard] Run the real Home loop in both presentations."""
    os.environ["VAPOR_REDUCE_MOTION"] = "1"
    os.environ["VAPOR_HOME_TEST_ROLE"] = role
    os.environ["VAPOR_HOME_TEST_RECEIPT"] = {"several": "done", "queue": "withdraw"}.get(role, "")
    os.environ["VAPOR_HOME_TEST_SAVED"] = str(Path(os.environ["HOME"]) / "screen")
    Gtk = host["Gtk"]
    Gdk = host["Gdk"]
    from gi.repository import Gio
    refs = [Gio.File.new_for_path(path) for path in ("/demo/spaced folder", "/demo/写真.png")]
    assert host["plain_paths"](refs) == "/demo/spaced folder\n/demo/写真.png"
    assert host["plain_paths"](refs + [Gio.File.new_for_uri("https://example.test/demo")]) is None
    assert host["plain_paths"](refs + [Gio.File.new_for_path("/demo/bad\nname")]) is None
    assert host["plain_paths"](refs * 17) is None
    text = "🍎\r\n# Read\r\n\r\n**Run** `café`\n[Open](action:1)"
    plan = {"role": 1, "text": text, "runs": [[6, 12, 1], [16, 23, 5], [24, 31, 4]]}
    runs = host["reader_runs"](plan)
    assert [(text[a:b], kind) for a, b, kind in runs] == [("# Read", 1), ("**Run**", 5), ("`café`", 4)]
    for bad in [[[1, 2, 1]], [[6, 12, 1], [8, 11, 1]], [[6, 12, 8]], [[6, 99, 1]], [[0, 1]]]:
        assert not host["reader_runs"]({**plan, "runs": bad})
    sample_buffer = Gtk.TextBuffer()
    sample_buffer.set_text(text)
    styles = host["reader_styles"](sample_buffer, (21, 15, 14, 12, 13))
    for a, b, kind in runs:
        sample_buffer.apply_tag(styles[kind], sample_buffer.get_iter_at_offset(a), sample_buffer.get_iter_at_offset(b))
    assert sample_buffer.get_iter_at_offset(text.index("café")).has_tag(styles[4])
    assert not sample_buffer.get_iter_at_offset(text.index("Open")).get_tags()
    assert host["text_of"](sample_buffer) == text
    command = "  echo café\n\t👩🏽‍💻  "
    paragraphs = [{"text": "更新"}, {"text": command}]
    assert host["reader_block"](paragraphs, 4, 8) == command
    assert host["reader_block"](paragraphs, 1, 5) is None
    assert host["reader_block"](paragraphs, 3, 3) is None
    # An inline button takes one buffer position and never enters a copied block.
    assert host["reader_block"](paragraphs, 3, 4, [{"paragraph": 0}]) is None
    assert host["reader_block"](paragraphs, 4, 4 + len(command), [{"paragraph": 0}]) == command
    def match(text, query, *args):
        buffer = Gtk.TextBuffer()
        buffer.set_text(text)
        return host["reader_match"](buffer, query, *args)

    text = "👩🏽‍💻 a+b\n茶 A+B"
    first = (text.index("a"), text.index("a") + 3)
    last = (len(text) - 3, len(text))
    assert match(text, "A+b") == (first, False)
    assert match(text, "a+b", first) == (last, False)
    assert match(text, "a+b", last) == (first, True)
    assert match(text, "a+b", first, True) == (last, True)
    assert match(text, "a+b", last, True) == (first, False)
    assert match(text, "[unknown]") == (None, False)
    assert match(text, "") == (None, False)
    assert match(text, "💻") == ((0, len("👩🏽‍💻")), False)
    assert match("cafe\u0301", "CAFÉ") == ((0, 5), False)
    assert match("CAFÉ", "cafe\u0301", None, True) == ((0, 4), False)
    snippet = "draft 123 👩🏽‍💻\ncafé 更新"

    def check_choices():
        chosen = []
        choices = [(f"Café {i}", "Group" if i % 2 else "", i == 99) for i in range(100)]
        window = Gtk.Window()
        window.set_default_size(1104, 740)
        # The first response can arrive before GTK allocates the window.
        first = host["Overview"](SimpleNamespace(window=window))
        sizing = []
        first.enqueue = sizing.append
        first.metrics("overview")
        assert sizing == [dict(op="overview", width=1104, zoom=100, compact=True)], sizing
        assert first.window_size() == (1104, 740)
        # A later acknowledgement changes the view while a terminal
        # request is queued. Only a draft handoff follows the new frame.
        for route in ("requests", "session", "prompt"):
            pending = host["Overview"](SimpleNamespace(window=window))
            pending.packet = {"frame": 9, "revision": 1}
            pending.view = {"draft": {"text": ""}}
            pending.editor = Gtk.TextView()
            sent = []
            pending.write = lambda _, intent: sent.append(intent)
            pending.waiting = {"op": "visible"}
            pending.terminal(route)
            assert not sent
            pending.packet["frame"] = 10
            pending.waiting = None
            pending.advance()
            assert sent[0]["frame"] == (10 if route == "prompt" else 9)
        button = Gtk.MenuButton()
        window.set_child(button)
        popover = Gtk.Popover()
        button.set_popover(popover)
        window.present()
        picker = host["ChoiceList"](popover, "Test", choices, chosen.append)
        button.popup()
        assert picker.list.get_selected_row().get_index() == 99
        picker.field.set_text("GROUP cafe")
        assert picker.list.get_selected_row().get_index() == 1
        assert picker.navigate(None, Gdk.KEY_Down, 0, 0)
        assert picker.list.get_selected_row().get_index() == 3
        assert not chosen
        picker.field.emit("activate")
        picker.field.emit("activate")
        assert chosen == [3]
        picker.field.set_text("")
        assert picker.list.get_selected_row().get_index() == 99
        picker.field.emit("stop-search")
        assert chosen == [3]
        window.destroy()

    def check_divider():
        # Deliver real GTK allocations and moves between two Home frames,
        # without waiting for the window resize timer.
        home = host["Overview"](SimpleNamespace())
        home.build_panes()
        panes = home.panes
        panes.set_start_child(Gtk.Box(width_request=200))
        panes.set_end_child(Gtk.Box(width_request=300))
        home.layout_split(376)
        panes.allocate(1104, 200, -1, None)
        assert panes.get_position() == 376 and home.preferred_split is None
        panes.set_position(333)
        assert home.preferred_split == 333
        panes.allocate(550, 200, -1, None)
        assert panes.get_position() < 333 and home.preferred_split == 333
        home.layout_split(0)
        panes.allocate(1104, 200, -1, None)
        home.layout_split(376)
        assert panes.get_position() == 333

        # The window can return to its original width before the resize
        # timer sees any change. No new Home frame will arrive.
        home.app.window = SimpleNamespace(get_mapped=lambda: True, get_width=panes.get_width)
        home.app.closing = False
        home.width = panes.get_width()
        home.view = {}
        home.fit_prompt = lambda: None
        requests = []
        home.metrics = lambda: requests.append("resize")
        panes.set_position(760)
        panes.allocate(940, 200, -1, None)
        assert panes.get_position() < 760 and home.preferred_split == 760
        panes.allocate(1104, 200, -1, None)
        assert home.resized() and not requests
        assert panes.get_position() == 760
        panes.allocate(940, 200, -1, None)
        panes.set_position(panes.props.min_position)
        panes.allocate(1104, 200, -1, None)
        home.layout_split(376)
        assert panes.get_position() == home.preferred_split == panes.props.min_position

    def check_page_targets():
        home = host["Overview"](SimpleNamespace())
        home.width = 1600
        home.page_buttons = {}
        home.direct_pages = None
        home.page_bar = Gtk.Box()
        home.page_strip = Gtk.ScrolledWindow()
        home.topbar = Gtk.Box()
        home.find = Gtk.SearchEntry()
        home.home = Gtk.Button()
        sent = []
        home.open_reader = sent.append

        def activity(epoch, frame, session):
            home.packet = {"epoch": epoch, "frame": frame}
            home.view = {"connected": True, "query": "", "draft": {}, "selected": session,
                         "controls": {"page": 1, "toolbar": [{"page": 2, "label": "Activity"}]}}
            home.show_pages(True, False)
            return home.page_buttons[2]

        first = activity("original", 1, "A")
        assert activity("original", 2, "A") == first
        second = activity("original", 3, "B")
        first.emit("clicked")
        assert not sent
        current = activity("restart", 1, "B")
        second.emit("clicked")
        assert not sent
        current.emit("clicked")
        assert sent == [dict(op="browse", frame=1, page=2)]

    check_page_targets()
    check_divider()
    check_choices()
    check_menu_focus()

    def focus(app):
        # The running window and its launcher must use the same icon.
        identity = app.get_application_id()
        assert identity == app.window.get_icon_name() == GLib.get_prgname()
        assert GLib.get_application_name() == app.window.get_title() == "Vapor"
        # Let the Wayland compositor focus each new toplevel.
        if os.environ.get("GDK_BACKEND") == "wayland":
            app.window.present()
            return
        # Xvfb alone has no window manager to focus a newly mapped surface.
        import gi
        gi.require_version("GdkX11", "4.0")
        from gi.repository import GdkX11
        surface = app.window.get_surface()
        x11 = CDLL("libX11.so.6")
        x11.XOpenDisplay.restype = c_void_p
        x11.XSetInputFocus.argtypes = c_void_p, c_ulong, c_ulong, c_ulong
        x11.XCloseDisplay.argtypes = [c_void_p]
        x11.XGetClassHint.argtypes = c_void_p, c_ulong, c_void_p
        x11.XFree.argtypes = [c_void_p]
        display = x11.XOpenDisplay(None)
        assert display
        xid = GdkX11.X11Surface.get_xid(surface)
        # XClassHint owns two strings, the resource name and class.
        hint = (c_void_p * 2)()
        try:
            assert x11.XGetClassHint(display, xid, hint)
            names = [c_char_p(p).value for p in hint if p]
            assert identity.encode() in names, names
            x11.XSetInputFocus(display, xid, 2, 0)
        finally:
            for pointer in hint:
                if pointer:
                    x11.XFree(pointer)
            x11.XCloseDisplay(display)

    def ready_to_type(app, _):
        home = app.home
        return (home.visible and home.view and home.editor.get_editable() and home.editor.get_mapped()
                and home.width == app.window.get_width() > 0 and home.editor.get_width() > 0
                and not home.waiting and not home.queue)

    @before_action("overview")
    def paste_text(app):
        home = app.home
        for name in ("find", "list", "reader", "editor"):
            assert Gtk.test_accessible_has_property(getattr(home, name), Gtk.AccessibleProperty.LABEL), name
        assert app.search.get_tooltip_text() == "Find a session (Ctrl+F)"
        home.panes.set_position(333)
        assert home.preferred_split == 333
        assert not app.home.review.get_sensitive()
        assert app.home.review.get_label() == "Review prompt…"
        buf = app.home.editor.get_buffer()
        app.window.get_clipboard().set(snippet)
        buf.paste_clipboard(app.window.get_clipboard(), None, True)

    def has_text(text):
        def received(app, _):
            return (app.home.view and app.home.view["draft"]["text"] == text
                    and host["text_of"](app.home.editor.get_buffer()) == text
                    and app.home.width == app.window.get_width()
                    and not app.home.waiting and not app.home.queue)
        return received

    def history(app, redo):
        app.home.editor.grab_focus()
        key = Gdk.KEY_y if redo else Gdk.KEY_z
        assert app.home.shortcut(None, key, 0, Gdk.ModifierType.CONTROL_MASK)

    def search_while_refreshing(app):
        home = app.home
        home.find.grab_focus()
        home.find.set_text("first")
        home.refresh()
        assert home.find.get_text() == "first"
        home.find.set_text("")
        pending = [i["query"] for i in [home.waiting, *home.queue] if i and i["op"] == "search"]
        assert pending and pending[-1] == "", pending
        home.find.set_text("flaky")
        assert not home.current_results()
        home.read_row(None, home.row_widgets[0][0])
        assert not any(i and i["op"] == "read" for i in [home.waiting, *home.queue])
        home.enqueue({"op": "visible", "active": False})
        home.enqueue({"op": "visible", "active": True})
        assert [i["active"] for i in home.queue[-2:]] == [False, True]

    def make_narrow(app):
        home = app.home
        assert home.page_strip.get_visible()
        # A restored query must enable the toolbar on this first frame.
        # A receipt does not guarantee a second frame.
        current = home.packet
        home.editor.grab_focus()
        home.receive({**current, "overview": {**home.view, "query": "Upload"}})
        assert home.find.get_text() == "Upload" and home.page_strip.get_sensitive()
        home.receive(current)
        assert home.find.get_text() == "" and home.page_strip.get_sensitive()
        home.preedit(None, "あ")
        assert not home.page_strip.get_sensitive()
        home.refresh()
        assert not home.page_strip.get_sensitive() and not home.destination.get_sensitive()
        home.preedit(None, "")
        home.finish_edit()
        assert home.page_strip.get_sensitive() and home.destination.get_sensitive()
        assert not home.waiting and not home.queue and home.view["draft"]["text"] == snippet
        assert home.page_strip.get_width() >= home.page_bar.measure(Gtk.Orientation.HORIZONTAL, -1).minimum
        assert home.panes.get_position() == 333
        minimum = app.window.measure(Gtk.Orientation.HORIZONTAL, -1).minimum
        assert minimum <= 550, minimum
        app.window.set_default_size(550, 460)

    @before_action("compact-list")
    def widen(app):
        home = app.home
        layout = home.editor.create_pango_layout(snippet)
        assert layout.get_unknown_glyphs_count() == 0, "Check CJK and emoji font coverage in the draft"
        assert app.window.get_width() <= 550
        assert home.filter.get_label() == "Filter"
        assert "Claude" in home.info.get_text(), home.info.get_text()
        assert not home.info.get_layout().is_ellipsized(), home.info.get_width()
        assert not home.page_strip.get_visible() and home.go.get_visible()
        assert home.view["draft"]["text"] == snippet
        assert home.editor.get_editable()
        app.window.set_default_size(1104, 740)

    def filter_sessions(app):
        home = app.home
        assert home.filter.get_visible()
        assert home.panes.get_position() == 333, home.panes.get_position()
        assert home.collapse.get_label() == "Hide list"
        assert home.filter.get_label() == "Filter"
        prompt = home.editor.get_pango_context().get_font_description()
        size = prompt.get_size() / host["Pango"].SCALE
        if prompt.get_size_is_absolute():
            dpi = home.editor.get_settings().get_property("gtk-xft-dpi") / 1024
            size *= 96 / (dpi if dpi > 0 else 96)
        else:
            size *= 96 / 72
        assert abs(size - home.view["style"][1]) < 0.25, (size, prompt.to_string())
        if home.view["style"][6]:
            assert home.balances.get_visible()
            home.toggle_sidebar()
            assert home.balances.get_visible() and not home.sidebar.get_visible()
            home.toggle_sidebar()
            assert home.balances.get_visible() and home.sidebar.get_visible()
            assert home.panes.get_position() == 333
        ctrl_shift = Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK
        assert home.shortcut(None, Gdk.KEY_F, 0, ctrl_shift)

    def menu_ready(app, _):
        home = app.home
        return home.filter.get_popover().get_mapped() and home.current_results() and not home.waiting and not home.queue

    def choose_needs(app):
        home = app.home
        menu = home.filter.get_popover().get_child()
        needs = menu.get_first_child().get_next_sibling()
        assert needs.get_label().startswith("Needs you (")
        needs.emit("clicked")
        assert any(i and i["op"] == "filter" for i in [home.waiting, *home.queue])

    def filtered(section):
        def ready(app, _):
            home = app.home
            return (home.view["filter"] == section and home.visible and not home.covered()
                    and home.current_results() and not home.waiting and not home.queue)
        return ready

    def all_sessions(app):
        home = app.home
        rows = home.rows
        assert rows and all(r["status"] == "Needs you" for r in rows)
        assert home.filter.get_label() == "Filter · Needs you"
        assert all(isinstance(icon, Gtk.Label) and icon.get_text() == "?" for _, _, _, icon, _ in home.row_widgets)
        assert all(title.has_css_class("attention") for _, title, *_ in home.row_widgets)
        assert all(not icon.get_parent().has_css_class("group-start") for _, _, _, icon, _ in home.row_widgets)
        assert len(rows) == home.view["filters"][1]["count"]
        assert home.view["draft"]["text"] == snippet
        home.pick_filter(None, "old", home.packet["frame"], 0)
        assert not any(i and i["op"] == "filter" for i in [home.waiting, *home.queue])
        home.filter.popup()

    def choose_all(app):
        home = app.home
        first = home.filter.get_popover().get_child().get_first_child()
        assert first.get_label().startswith("All (")
        first.emit("clicked")
        assert any(i and i["op"] == "filter" for i in [home.waiting, *home.queue])

    def empty_search(app):
        home = app.home
        home.sessions()
        home.find.set_text("no such session 723489")

    def clear_search(app):
        home = app.home
        assert not home.rows and home.clear_button.get_visible()
        assert home.clear_button.get_label() == "Clear search"
        home.clear_button.emit("clicked")
        assert home.view["draft"]["text"] == snippet

    def find_session(app):
        home = app.home
        assert len(home.rows) == 13
        search_while_refreshing(app)
        # The text changed but the corresponding rows have not arrived yet.
        home.find.emit("activate")
        assert not any(i and i["op"] == "read" for i in [home.waiting, *home.queue])

    def select_result(app):
        # Home has accepted the query, but history can still replace the first match.
        home = app.home
        settled = home.packet
        provisional = {**home.rows[0], "id": "previous-match"}
        home.receive({**settled, "overview": {**home.view, "waiting": True, "rows": [provisional]}})
        assert home.current_results() and home.rows[0]["id"] == "previous-match"
        home.find.emit("activate")
        home.find.emit("next-match")
        assert not any(i and i["op"] == "read" for i in [home.waiting, *home.queue])
        home.receive(settled)
        assert app.home.info.get_text().startswith("1 match") and "matches" not in app.home.info.get_text()
        app.home.find.emit("activate")

    old_link = []

    def use_link(page):
        def visit(app):
            home = app.home
            assert home.page_strip.get_visible()
            assert home.page_strip.get_sensitive()
            labels = [item.get_label() for item in home.page_buttons.values()]
            if home.showing_session():
                assert labels == ["Overview", "Latest answer", "Activity"]
                if not old_link:
                    old_link.append(home.page_buttons[2])
            else:
                assert labels == ["Overview", "Needs you", "Missions", "Usage"]
                if old_link:
                    old_link.pop().emit("clicked")
                    assert not home.waiting and not home.queue
            active = home.view["controls"]["page"]
            assert home.page_buttons[active].get_active()
            assert home.view["draft"]["text"] == snippet
            home.page_buttons[page].emit("clicked")

        return visit

    def jump_to_session(app):
        home = app.home
        epoch, frame = home.packet["epoch"], home.packet["frame"]
        row = home.rows[0]
        home.read_session("expired", frame, row["id"])
        home.read_session(epoch, frame - 1, row["id"])
        home.read_session(epoch, frame, "missing")
        assert not home.waiting and not home.queue
        assert home.shortcut(None, Gdk.KEY_k, 0, Gdk.ModifierType.CONTROL_MASK)
        picker = home.go.get_popover().get_child()
        picker.field.set_text("upload test " + row["folder"])
        matches = [item for item, _ in picker.entries if item.get_visible()]
        assert len(matches) == 1 and row["title"] in matches[0].get_child().get_text()
        assert home.find.get_text() == "flaky" and home.view["draft"]["text"] == snippet
        picker.field.emit("activate")

    def choose_request(app):
        home = app.home
        assert home.item_picker.get_label() == "Requests" and home.item_picker.get_visible()
        home.select_request("old", home.packet["frame"], 1)
        home.select_request(home.packet["epoch"], home.packet["frame"], 4)
        assert not any(i and i["op"] == "request" for i in [home.waiting, *home.queue])
        home.item_picker.popup()
        picker = home.item_picker.get_popover().get_child()
        picker.field.set_text("counters")
        assert picker.list.get_selected_row().get_index() == 1
        picker.field.emit("activate")

    def select_heading(app):
        home = app.home
        assert not home.view["links"] and len(home.view["actions"]) == 3
        assert home.reader_buttons[0].get_label() == "Select request"
        home.reader_buttons[0].emit("clicked")

    def review_usage(app):
        home = app.home
        assert not home.view["links"]
        button = next(b for b in home.reader_buttons if b.get_label() == "Review refresh…")
        assert button.get_focusable()
        button.emit("clicked")
        assert any(i and i["op"] == "follow" for i in [home.waiting, *home.queue])

    @before_action("usage-review")
    def cancel_usage(app):
        home = app.home
        assert home.view["review"]["confirm"] == "Read again"
        assert "local clients" in host["text_of"](home.reader.get_buffer())
        assert home.view["draft"]["text"] == snippet
        home.cancel_review()

    previous_buttons = []

    def settings_back(app):
        home = app.home
        assert home.visit_bar.get_visible()
        previous_buttons.append((home.visit_bar.get_first_child(), home.view["visits"]["current"]))
        back = previous_buttons[0][0]
        assert back.get_sensitive()
        for entry in (home.reader_find.field.get_delegate(), home.find.get_delegate(), home.editor):
            entry.emit("preedit-changed", "あ")
            assert not back.get_sensitive()
            assert not home.shortcut(None, Gdk.KEY_Left, 0, Gdk.ModifierType.ALT_MASK)
            home.refresh()
            assert not back.get_sensitive()
            entry.emit("preedit-changed", "")
            home.finish_edit()
            assert back.get_sensitive() and not home.waiting and not home.queue
        assert home.shortcut(None, Gdk.KEY_Left, 0, Gdk.ModifierType.ALT_MASK)
        assert not back.get_sensitive()

    def request_forward(app):
        home = app.home
        assert home.view["requests"][0]["selected"] and not home.view.get("review")
        assert home.view["draft"]["text"] == snippet
        previous_buttons[0][0].emit("clicked")
        assert not home.waiting and not home.queue
        button = home.visit_bar.get_last_child()
        assert button.get_sensitive()
        button.emit("clicked")

    def review_setting(app):
        home = app.home
        assert home.view["visits"]["current"] == previous_buttons[0][1]
        assert not home.travel(True)
        assert not home.view["links"]
        index = next(i for i, action in enumerate(home.view["actions"])
                     if "Continue incomplete turns" in home.view["reader"][action["paragraph"]]["text"])
        assert home.reader_buttons[index].get_label() == "Review turning off…"
        assert home.editor.get_editable()
        home.reader_buttons[index].emit("clicked")
        # No GLib turn or reply from Home between the click and typing.
        assert home.switching() and not home.editor.get_editable()
        assert not home.editor.get_buffer().insert_interactive_at_cursor("!", -1, home.editor.get_editable())
        assert host["text_of"](home.editor.get_buffer()) == snippet

    @before_action("setting-review")
    def cancel_setting(app):
        home = app.home
        assert not home.travel(False)
        assert home.view["review"]["confirm"] == "Turn off"
        assert "After saving · Off" in host["text_of"](home.reader.get_buffer())
        assert home.view["draft"]["text"] == snippet
        home.cancel_review()

    def open_missions(app):
        home = app.home
        assert home.view["selected"] == home.rows[0]["id"]
        assert home.view["draft"]["text"] == snippet and not home.view.get("review")
        assert home.shortcut(None, Gdk.KEY_k, 0, Gdk.ModifierType.CONTROL_MASK)
        picker = home.go.get_popover().get_child()
        assert isinstance(picker, host["ChoiceList"])
        picker.field.set_text("misS")
        assert "Missions" in picker.list.get_selected_row().get_child().get_text()
        assert home.find.get_text() == "flaky"
        picker.field.emit("activate")

    @before_action("missions")
    def open_mission_detail(app):
        home = app.home
        text = host["text_of"](home.reader.get_buffer())
        assert text.count("4 P1 unassigned") == 1
        assert any("Answer new issues" in line and "4 P1 unassigned" in line
                   for line in text.splitlines())
        assert text.index("4 P1 unassigned") < text.index("Six answered today")
        assert all("Fix the resize test" not in p["text"] for p in home.view["reader"])
        details = next(button for button in home.reader_buttons if button.get_label() == "Details")
        assert details.get_parent() == home.reader and details.get_focusable()
        home.follow(None, "retired", home.packet["frame"], 0)
        home.follow(None, home.packet["epoch"], home.packet["frame"], len(home.reader_buttons))
        assert not any(i and i["op"] == "follow" for i in [home.waiting, *home.queue])
        details.emit("clicked")

    def close_mission_detail(app):
        home = app.home
        assert home.view["draft"]["text"] == snippet and home.view["query"] == "flaky"
        buf = home.reader.get_buffer()
        match, _ = host["reader_match"](buf, "Fix the resize test")
        buf.select_range(*(buf.get_iter_at_offset(i) for i in match))
        assert home.selected_block().startswith("Fix the resize test")
        # An unrelated edit produces another frame of the same page. A
        # detached button must not act on that frame or drop the selection.
        source = home.packet
        stale = home.reader_buttons[0]
        home.packet = {**source, "frame": source["frame"] + 1}
        home.render_reader()
        stale.emit("clicked")
        assert not any(i and i["op"] == "follow" for i in [home.waiting, *home.queue])
        assert home.reader.get_buffer() == buf and home.selected_block().startswith("Fix the resize test")
        home.packet = source
        home.render_reader()
        next(b for b in home.reader_buttons if b.get_label() == "All missions").emit("clicked")

    def open_report(app):
        home = app.home
        assert "Six answered today" in host["text_of"](home.reader.get_buffer())
        index = next(i for i, link in enumerate(home.view["links"])
                     if link["label"] == "Details"
                     and "Answer new issues" in home.view["reader"][link["paragraph"]]["text"])
        home.reader_buttons[index].emit("clicked")

    def close_report(app):
        home = app.home
        # Check the GTK text after following the report from the short list.
        text = host["text_of"](home.reader.get_buffer())
        assert text.index("w1 result #4") < text.index("w1 problem #3")
        assert text.count("Six answered today, none left.") == 1
        assert text.count("Current findings · 4 unassigned · 4 P1 pending") == 1
        assert "Status without these reports · Six issues need a reply" in text
        assert home.view["draft"]["text"] == snippet and home.view["query"] == "flaky"
        next(b for b in home.reader_buttons if b.get_label() == "All missions").emit("clicked")

    def open_worker(app):
        home = app.home
        # A v1 Home without the newer fields still offers its workers.
        current = home.packet
        legacy = {k: v for k, v in home.view.items() if k not in ("requests", "composer")}
        legacy["layout"] = {name: {k: v for k, v in panes.items() if k != "picker"}
                            for name, panes in home.view["layout"].items()}
        home.receive({**current, "overview": legacy})
        assert home.item_picker.get_visible() and not home.missions.get_visible()
        home.receive(current)
        assert home.item_picker.get_visible() and not home.missions.get_visible()
        assert home.view["selected"] == home.rows[0]["id"]
        home.inspect_worker(None, "retired", home.packet["frame"], 0)
        assert not any(i and i["op"] == "worker" for i in [home.waiting, *home.queue])
        home.item_picker.popup()
        picker = home.item_picker.get_popover().get_child()
        picker.field.set_text("no such worker")
        assert picker.empty.get_visible() and picker.list.get_selected_row() is None
        picker.field.emit("activate")
        assert not any(i and i["op"] == "worker" for i in [home.waiting, *home.queue])
        picker.field.set_text("resize")
        assert picker.list.get_selected_row().get_child().get_text().startswith("Fix the resize test")
        picker.field.emit("activate")

    def back_to_missions(app):
        home = app.home
        assert home.reading_session() == "m0-w0"
        assert home.view["reader"][0]["text"] == "Fix the resize test"
        assert not home.respond.get_visible() and home.missions.get_visible()
        assert home.view["draft"]["text"] == snippet and home.view["query"] == "flaky"
        home.missions.emit("clicked")

    def return_to_session(app):
        home = app.home
        assert "Six answered today" in host["text_of"](home.reader.get_buffer())
        assert home.view["draft"]["text"] == snippet and home.view["query"] == "flaky"
        home.browse(None, home.packet["frame"], 1)

    def copy_title(app):
        buf = app.home.reader.get_buffer()
        title = app.home.rows[0]["title"]
        assert title == "Fix the flaky upload test"
        buf.select_range(buf.get_start_iter(), buf.get_iter_at_offset(3))
        assert buf.get_selection_bounds()
        buf.copy_clipboard(app.window.get_clipboard())

    def copy_paragraph(app):
        buf = app.home.reader.get_buffer()
        assert app.home.copy_block.get_enabled()
        assert not app.home.copy_selected_block(app.home.reader_version - 1)
        app.home.reader.grab_focus()
        assert app.home.shortcut(None, Gdk.KEY_c, 0, Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.ALT_MASK)
        assert tuple(p.get_offset() for p in buf.get_selection_bounds()) == (0, 3)

    def find_in_reader(app):
        home = app.home
        ctrl = Gdk.ModifierType.CONTROL_MASK
        start = home.view["selected"]
        buffer = home.reader.get_buffer()
        primary = app.window.get_primary_clipboard()
        previous = primary.get_content()
        assert tuple(p.get_offset() for p in buffer.get_selection_bounds()) == (0, 3)
        assert home.shortcut(None, Gdk.KEY_f, 0, ctrl | Gdk.ModifierType.ALT_MASK)
        search = home.reader_find
        assert search.bar.get_visible()
        search.field.set_text("unknown-part-5507")
        assert search.result.get_text() == "No match"
        search.field.set_text("FLAKY")
        a, b = (buffer.get_iter_at_offset(n) for n in search.match)
        tag = buffer.get_tag_table().lookup("reader-find")
        assert a.has_tag(tag) and not b.has_tag(tag)
        assert buffer.get_text(a, b, True) == "flaky"
        assert home.shortcut(None, Gdk.KEY_f, 0, ctrl | Gdk.ModifierType.ALT_MASK)
        assert home.shortcut(None, Gdk.KEY_g, 0, ctrl)
        assert home.shortcut(None, Gdk.KEY_G, 0, ctrl | Gdk.ModifierType.SHIFT_MASK)
        assert home.shortcut(None, Gdk.KEY_Escape, 0, 0)
        assert not search.bar.get_visible() and search.field.get_text() == ""
        assert search.match is None and not a.has_tag(tag)
        assert tuple(p.get_offset() for p in buffer.get_selection_bounds()) == (0, 3)
        assert primary.get_content() == previous
        assert home.view["selected"] == start and home.find.get_text() == "flaky"
        assert home.view["draft"]["text"] == snippet
        home.scale(10)

    def pick_emoji(app):
        buf = app.home.editor.get_buffer()
        start = snippet.index("👩")
        buf.select_range(buf.get_iter_at_offset(start), buf.get_iter_at_offset(snippet.index("\n")))
        buf.copy_clipboard(app.window.get_clipboard())

    def verify_zoom(app):
        assert app.home.reader.get_buffer().get_selection_bounds()
        if app.home.view["style"][6] > 0:
            app.home.toggle_sidebar()
            assert not app.home.sidebar.get_visible()
            assert app.home.shortcut(None, Gdk.KEY_f, 0, Gdk.ModifierType.CONTROL_MASK)
            assert app.home.sidebar.get_visible()
            assert app.home.reader.get_buffer().get_selection_bounds()
        app.home.refresh()
        bounds = app.home.editor.get_buffer().get_selection_bounds()
        assert tuple(p.get_offset() for p in bounds) == (snippet.index("👩"), snippet.index("\n"))
        assert app.home.receipt is not None
        app.home.terminal("prompt")

    # [queue.person-answers] [queue.answer-once] [screen.select]
    if role == "article":
        original = "🍇 café\n# Release plan\n\nTry **local mode** with `vapor home`.\n\n## Checks\n\n```sh\nvapor --version\n```\n\nVerify the preview before sending."
        sizes = []

        def open_article(app):
            home = app.home
            home.read_session(home.packet["epoch"], home.packet["frame"], "s5")

        def pin(app):
            home = app.home
            assert home.view.get("pinnable")
            assert home.shortcut(None, Gdk.KEY_p, 0, Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK)

        def read_activity(app):
            home = app.home
            reference = home.reference
            assert not reference.reader.get_editable()
            assert host["text_of"](reference.reader.get_buffer()) == host["text_of"](home.reader.get_buffer())
            assert reference.shortcut(None, Gdk.KEY_f, 0, Gdk.ModifierType.CONTROL_MASK)
            assert reference.find.bar.get_visible()
            reference.find.close()
            focus(app)

        def switch_page(app):
            home = app.home
            home.browse(None, home.packet["frame"], 2)

        def formatted(app, _):
            home = app.home
            return (not home.waiting and not home.queue and home.view["controls"]["page"] == 2
                    and original in host["text_of"](home.reader.get_buffer()))

        address = "https://example.invalid/review?tab=1#approval"
        retired = []

        def preview_address(app):
            home = app.home
            button = next(b for b in home.reader_buttons if b.get_label() == "Inspect link…")
            assert button.get_focusable()
            button.emit("clicked")
            assert home.switching() and not home.editor.get_editable()

        def copy_address(app):
            home = app.home
            panel = home.view["review"]
            assert panel["confirm"] == "Open in browser" and not panel["options"]
            assert home.view["reader"][panel["address"]]["text"] == address
            assert home.cancel.get_label() == "Done"
            retired.append((home.copy_link, home.address_target))
            home.copy_link.emit("clicked")
            assert not any(i and i["op"] == "confirm" for i in [home.waiting, *home.queue])

        def inspect(app):
            home = app.home
            assert home.copy_link is None
            assert home.review_key is None and not home.address_target
            home.copy_address(*retired.pop())
            buf = home.reader.get_buffer()
            source = buf.get_slice(*buf.get_bounds(), True)

            def tags(value):
                return {tag.props.name for tag in buf.get_iter_at_offset(source.index(value)).get_tags()}

            for text, name in (("# Release plan", "heading"), ("**local mode", "strong"),
                               ("vapor home", "code"), ("vapor --version", "listing"),
                               ("+ REVIEW", "add"), ("- DRAFT", "remove"), ("Failed  No preview", "failure")):
                assert "reader-" + name in tags(text), (name, tags(text))
            assert "reader-heading" not in tags("# just a command")
            start = source.index("café")
            buf.select_range(buf.get_iter_at_offset(start), buf.get_iter_at_offset(start + 4))
            assert home.selected_block() == original
            sizes.append(home.view["style"][1])
            home.scale(10)

        def enlarged(app):
            home = app.home
            assert home.selected_block() == original
            assert home.view["style"][1] > sizes[0]
            assert home.reference is not None
            assert "Failed  No preview" not in host["text_of"](home.reference.reader.get_buffer())
            assert home.can_pin_reader()
            app.window.set_default_size(550, 460)

        def hide_article(app):
            home = app.home
            home.sessions()
            assert not home.can_pin_reader()
            home.pin()
            assert not any(i and i["op"] == "pin" for i in [home.waiting, *home.queue])
            assert home.reference is not None
            home.reference.window.close()

        def unpinned(app, _):
            return not app.home.reference and not app.home.view["reference"] and not app.home.waiting

        def done(app):
            assert app.home.selected_block() == original
            app.quit()

        journey([binary, "--exact", "the_program_in_the_terminal", "--nocapture"],
                [(lambda app, _: app.window.get_mapped(), focus), (ready_to_type, open_article),
                 (lambda app, _: app.home.reading_session() == "s5" and not app.home.waiting, pin),
                 (lambda app, _: app.home.reference and app.home.reference.window.get_mapped(), read_activity),
                 (lambda app, _: app.window.is_active() and not app.home.waiting and not app.home.queue, switch_page),
                 (formatted, preview_address),
                 (lambda app, _: app.home.copy_link and app.home.copy_link.get_mapped() and not app.home.waiting, copy_address),
                 (copied(address), lambda app: app.home.cancel_review()),
                 (formatted, inspect), (formatted, enlarged),
                 (lambda app, text: formatted(app, text) and app.home.view["style"][6] == 0, hide_article),
                 (unpinned, done)])
        return

    if role == "queue":
        # [sessions.open] The two explicit reviews share Home with the TUI.
        # Neither checking nor returning to the saved draft repeats Send.
        text = "Reply for the café"
        effects = Path(os.environ["VAPOR_HOME_TEST_SAVED"]).with_suffix(".effects")

        def open_reply(app):
            home = app.home
            home.read_session(home.packet["epoch"], home.packet["frame"], "s0")

        def type_reply(app):
            app.window.get_clipboard().set(text)
            app.home.editor.get_buffer().paste_clipboard(app.window.get_clipboard(), None, True)

        def confirm(label):
            def click(app):
                home = app.home
                assert home.review.get_label() == label
                assert text in host["text_of"](home.reader.get_buffer())
                if label == "Withdraw reply":
                    assert home.view["review"]["resolution"]
                    assert host["review_instruction"](home.view["review"]) == "Review pending reply"
                home.review.emit("clicked")
            return click

        def ready(app, _):
            home = app.home
            return (home.review_key and home.review.get_sensitive()
                    and not home.waiting and not home.queue and not home.resizing())

        def can_check(app, _):
            home = app.home
            return home.can_check_reply() and home.resolve.get_visible() and home.resolve.get_sensitive()

        def check(app):
            home = app.home
            assert home.review.get_label() == "Check status" and not home.editor.get_editable()
            assert home.resolve.get_label() == "Withdraw…" and not home.steer.get_visible()
            home.review.emit("clicked")
            assert not home.can_check_reply()

        def restored_reply(app):
            assert host["text_of"](app.home.editor.get_buffer()) == text
            assert not app.home.resolve.get_visible()
            assert "Draft kept" in app.home.view["conversation"]["status"]
            events = effects.read_text().splitlines()
            assert "check" in events and [e for e in events if e != "check"] == ["queue", "withdraw"]
            app.quit()

        journey([binary, "--exact", "the_program_in_the_terminal", "--nocapture"], [
            (lambda app, _: app.window.get_mapped(), focus),
            (ready_to_type, open_reply),
            (lambda app, _: app.home.respond.get_sensitive() and not app.home.waiting,
             lambda app: app.home.respond.emit("clicked")),
            (lambda app, t: ready_to_type(app, t) and app.home.replying(), type_reply),
            (lambda app, t: has_text(text)(app, t) and app.home.view["conversation"]["queue"],
             lambda app: app.home.review.emit("clicked")),
            (ready, confirm("Queue reply")),
            (can_check, check),
            (can_check, lambda app: app.home.resolve.emit("clicked")),
            (ready, confirm("Withdraw reply")),
            (lambda app, t: ready_to_type(app, t) and "Draft kept" in app.home.view["conversation"]["status"],
             restored_reply),
        ])
        return

    if role == "defaults":
        effects = Path(os.environ["VAPOR_HOME_TEST_SAVED"]).with_suffix(".effects")
        retired = []

        def presented(app, _):
            home = app.home
            return (home.visible and home.review_key and not home.picker and not home.waiting and not home.queue
                    and home.width == app.window.get_width() and home.reader.get_mapped() and not home.resizing())

        def turn(app):
            home = app.home
            panel = home.view["review"]
            assert panel["defaults"] and not panel["saving"] and len(panel["options"]) == 1
            assert home.review.get_label() == "Save defaults" and home.cancel.get_label() == "Later"
            assert home.answers.get_label() == "Change a default…" and not home.editor.get_editable()
            assert host["review_instruction"](panel) == "Review before saving"
            assert "Managed" in host["text_of"](home.reader.get_buffer())
            choice, = home.reader_buttons
            assert choice.get_label().startswith("Turn off ")
            retired.append((panel["key"], choice))
            choice.emit("clicked")
            assert home.switching()

        def defer_setup(app):
            home = app.home
            key, old = retired[0]
            assert home.review_key != key and home.view["review"]["options"][0].startswith("Turn on ")
            old.emit("clicked")
            assert not home.switching() and not effects.exists()
            home.cancel.emit("clicked")

        def deferred(app):
            assert not app.home.review_key and not effects.exists()
            app.quit()

        journey([binary, "--exact", "the_program_in_the_terminal", "--nocapture"], [
            (lambda app, _: app.window.get_mapped(), focus), (presented, turn),
            (presented, defer_setup), (ready_to_type, deferred),
        ])
        return

    if role in ("writing", "several", "other", "permission"):
        prompt = "Keep this prompt"
        words = "SQLite\nfor the café"
        effects = Path(os.environ["VAPOR_HOME_TEST_SAVED"]).with_suffix(".effects")

        def paste(value):
            def apply(app):
                app.window.get_clipboard().set(value)
                app.home.editor.get_buffer().paste_clipboard(app.window.get_clipboard(), None, True)
            return apply

        def received(app, _):
            home = app.home
            return (home.review_key and not home.picker and not home.waiting and not home.queue
                    and home.width == app.window.get_width() and home.reader.get_mapped())

        def choose(label):
            def click(app):
                home = app.home
                assert home.answers.get_visible()
                home.answers.popup()
                picker = home.answers.get_popover().get_child()
                picker.field.grab_focus()
                picker.field.set_text(label)
                picker.field.emit("activate")
            return click

        old_choices = []

        def inline(label):
            def click(app):
                home = app.home
                assert not home.covered() and not home.switching()
                for retired in old_choices:
                    retired.emit("clicked")
                    assert not home.switching()
                # Select each whole answer and its last character, including
                # after several inline buttons. Count the button, never copy it.
                if role == "several":
                    buf = home.reader.get_buffer()
                    for index, anchor in home.reader_anchors:
                        paragraph = home.view["review"]["choices"][index]["paragraph"]
                        expected = home.view["reader"][paragraph]["text"]
                        end = buf.get_iter_at_child_anchor(anchor)
                        for length in (len(expected), 1):
                            buf.select_range(end, buf.get_iter_at_offset(end.get_offset() - length))
                            assert home.selected_block() == expected
                        buf.select_range(end, buf.get_iter_at_offset(end.get_offset() + 1))
                        assert home.selected_block() is None
                    buf.place_cursor(buf.get_start_iter())
                choice, = [b for b in home.reader_buttons if b.get_label() == label]
                assert Gtk.test_accessible_has_property(choice, Gtk.AccessibleProperty.LABEL)
                assert not effects.exists() or not effects.read_text()
                old_choices.append(choice)
                choice.emit("clicked")
                assert home.switching()
            return click

        def insert(app):
            home = app.home
            assert not home.reader_buttons
            assert home.view["draft"]["answer"] == home.review_key
            assert home.editor.has_focus() and home.editor.get_editable()
            assert not home.review.get_sensitive()
            assert home.view["review"]["through"] == 0
            assert Gtk.test_accessible_has_property(home.editor, Gtk.AccessibleProperty.LABEL)
            paste(words)(app)

        def preview(app):
            home = app.home
            assert home.review.get_sensitive()
            buffer = home.editor.get_buffer()
            buffer.select_range(*buffer.get_bounds())
            assert buffer.get_has_selection()
            assert home.shortcut(None, Gdk.KEY_Return, 0, Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK)
            assert not home.editor.get_editable()

        @before_action(role + "-review")
        def check(app):
            home = app.home
            if role == "several":
                check_inline_alignment(home.reader, home.reader_anchors)
            assert not home.compose.get_visible() and not home.editor.get_editable()
            panel = home.view["review"]
            assert panel["selected"] == {"writing": [], "several": [0, 2], "other": [1], "permission": [1]}[role]
            # Hold the acknowledgment. An old editor or menu must not send
            # an intent while Home is still calculating the new frame.
            home.waiting = {"op": "resize"}
            try:
                home.reopen_answer()
                home.show_answers(home.answers.get_popover())
                assert not home.queue and not home.picker
            finally:
                home.waiting = None
            if role == "permission":
                assert panel["permission"] and not panel["written"]
                source = host["text_of"](home.reader.get_buffer())
                assert "make **check**\nverify 'café'" in source
                assert "could not verify" in source and "Your decision · Reject" in source
                assert home.review.get_label() == "Send decision"
            elif role != "several":
                assert panel["written"]
                expect = "Postgres\n" + words if role == "other" else words
                assert expect in host["text_of"](home.reader.get_buffer())
                assert home.edit_answer.get_visible() == (role == "writing")
            # The shortcut may enter a preview. It can never confirm one.
            assert home.shortcut(None, Gdk.KEY_Return, 0, Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK)
            assert not effects.exists()
            if role == "several":
                home.review.emit("clicked")
                return
            assert home.shortcut(None, Gdk.KEY_Escape, 0, Gdk.ModifierType(0))

        def dismiss(app):
            home = app.home
            assert home.delivery.get_mapped() and home.result.get_text() == "Answer accepted"
            assert home.dismiss_result.get_visible() and not home.show_start.get_visible()
            assert effects.read_text().splitlines() == ["several"]
            home.dismiss_result.emit("clicked")

        def finished(app):
            if role == "several":
                assert not app.home.delivery.get_visible()
                assert effects.read_text().splitlines() == ["several"]
            else:
                assert not effects.exists()
                assert app.home.editor.has_focus()
            assert app.home.editor.get_editable()
            app.quit()

        steps = [(lambda app, _: app.window.get_mapped(), focus),
                 (ready_to_type, paste(prompt)),
                 (has_text(prompt), lambda app: app.home.navigate("requests"))]
        if role == "permission":
            steps.extend((received, action) for action in (inline("Choose 1"), choose("Reject")))
        elif role == "several":
            steps.extend((received, action) for action in (inline("Select 3"), choose("Postgres"),
                                                            inline("Select 1"), inline("Remove 2")))
        else:
            if role == "other":
                steps.extend([(received, choose("Postgres")), (received, inline("Write…"))])
            steps.extend([(lambda app, text: received(app, text) and ready_to_type(app, text), insert),
                          (has_text(words), lambda app: history(app, False)),
                          (has_text(""), lambda app: history(app, True)),
                          (has_text(words), preview)])
            if role == "writing":
                steps.extend([(received, lambda app: app.home.edit_answer.emit("clicked")),
                              (has_text(words), preview)])
        steps.append((lambda app, text: received(app, text) and app.home.review.get_sensitive(), check))
        if role == "several":
            steps.append((lambda app, text: app.home.delivery.get_mapped() and app.home.dismiss_result
                          and app.home.dismiss_result.get_sensitive() and app.home.dismiss_result.get_visible(), dismiss))
        steps.append((lambda app, text: not app.home.review_key and not app.home.view.get("delivery")
                      and has_text(prompt)(app, text), finished))
        journey([binary, "--exact", "the_program_in_the_terminal", "--nocapture"], steps)
        return

    if role == "review":
        draft = "\n".join(f"Line {n} · Check the next item" for n in range(1, 76))
        effects = Path(os.environ["VAPOR_HOME_TEST_SAVED"]).with_suffix(".effects")

        def paste_long(app):
            assert app.home.hint.get_visible() and not app.home.hint.get_can_target()
            assert app.home.compose.get_size_request()[1] == app.home.view["composer"][0]
            app.window.get_clipboard().set(draft)
            app.home.editor.get_buffer().paste_clipboard(app.window.get_clipboard(), None, True)

        def open_review(app):
            assert not app.home.hint.get_visible()
            low, high = app.home.view["composer"]
            assert low < app.home.compose.get_size_request()[1] <= high
            assert app.home.view["launch"] and app.home.review.get_sensitive()
            app.home.review.emit("clicked")
            assert not app.home.editor.get_editable()
            assert app.home.switching()
            app.home.navigate("prompt")
            assert sum(i["op"] == "review" for i in [app.home.waiting, *app.home.queue] if i) == 1
            # The review can arrive while a different picker covers it.
            assert app.home.shortcut(None, Gdk.KEY_k, 0, Gdk.ModifierType.CONTROL_MASK)

        def uncover_review(app):
            home = app.home
            picker = home.go.get_popover().get_child()
            assert picker.expired and picker.get_mapped()
            assert home.review_area() is None and home.exposure == (home.packet["frame"], None)
            assert home.view["review"]["through"] == 0 and not home.review.get_sensitive()
            # A gap must still win when a later paragraph uses a new role.
            buf = home.reader.get_buffer()
            offset = 0
            for paragraph in home.view["reader"]:
                offset += len(paragraph["text"])
                tags = buf.get_iter_at_offset(offset).get_tags()
                spacing = [tag for tag in tags if tag.props.pixels_below_lines_set]
                assert max(spacing, key=lambda tag: tag.get_priority()).props.pixels_below_lines == paragraph["gap"]
                offset += 1
            picker.field.emit("stop-search")

        def expire_answers(app):
            # Simulate a withdrawn question after the real prompt review has
            # ended. Never replace a live review with a synthetic question.
            home = app.home
            current = home.packet
            assert not home.review_key and home.editor.get_editable()
            home.editor.grab_focus()
            buf = home.editor.get_buffer()
            buf.select_range(buf.get_start_iter(), buf.get_iter_at_offset(4))
            panel = {"key": "test", "confirm": "Send", "complete": False, "ready": False,
                     "through": 0, "options": ["Alpha", "Beta"], "picked": None}
            layout = {key: {**mode, "list": False, "reader": True, "editor": False}
                      for key, mode in home.view["layout"].items()}
            # Like Home, replace the page's reader and links together.
            # Leaving overview links on a question is an invalid frame.
            reader = [{"role": 1, "gap": 4, "text": value} for value in panel["options"]]
            panel["choices"] = [{"paragraph": i, "choice": i, "label": f"Choose {i + 1}"}
                                for i in range(len(reader))]
            page = {**home.view, "review": panel, "layout": layout, "reader": reader, "links": []}
            home.receive({**current, "overview": page})
            inline = home.reader_buttons[0]
            assert inline.get_label() == "Choose 1"
            home.answers.popup()
            picker = home.answers.get_popover().get_child()
            picker.field.grab_focus()
            picker.field.set_text("a")
            home.receive(current)
            assert home.editor.get_editable() and picker.get_mapped() and picker.expired
            target = app.window.get_focus()
            assert target == picker.field or target.is_ancestor(picker.field)
            target.insert_text("x", target.get_position())
            assert "x" in picker.field.get_text()
            picker.field.emit("activate")
            assert host["text_of"](home.editor.get_buffer()) == draft
            assert not any(i and i["op"] == "choose" for i in [home.waiting, *home.queue])
            picker.field.emit("stop-search")
            assert not home.picker and home.editor.get_editable() and not effects.exists()
            inline.emit("clicked")
            assert not any(i and i["op"] == "choose" for i in [home.waiting, *home.queue])

        def jump(app):
            home = app.home
            assert not home.page_strip.get_visible()
            assert app.search.get_tooltip_text() == "Find in reader (Ctrl+F)"
            key = home.review_key
            previous = (home.collapsed, home.narrow_reader)
            app.search.emit("clicked")
            assert home.reader_find.bar.get_visible()
            assert home.shortcut(None, Gdk.KEY_Escape, 0, 0)
            assert not home.reader_find.bar.get_visible()
            assert home.shortcut(None, Gdk.KEY_f, 0, Gdk.ModifierType.CONTROL_MASK)
            assert home.reader_find.bar.get_visible()
            assert home.shortcut(None, Gdk.KEY_Escape, 0, 0)
            assert home.review_key == key and not effects.exists()
            assert (home.collapsed, home.narrow_reader) == previous
            scroll = app.home.transcript.get_vadjustment()
            assert scroll.get_upper() > 2 * scroll.get_page_size()
            scroll.set_value(scroll.get_upper())

        def missing(app):
            panel = app.home.view["review"]
            assert not panel["ready"] and not panel["complete"]
            assert not app.home.review.get_sensitive() and not effects.exists()
            assert app.home.review_area()["top"] > panel["through"]
            app.home.unread.emit("clicked")

        def presented(app, _):
            panel = app.home.view["review"]
            if panel["ready"]:
                return app.home.review.get_sensitive()
            if app.home.unread.get_sensitive():
                app.home.unread.emit("clicked")
            return False

        def moved(app):
            # Change the layout after a pointer press. The old release must
            # not send, including after the new display finishes its hold.
            app.home.start_press()
            app.home.scale(10)

        def cancel(app):
            app.home.end_press()
            app.home.review.emit("clicked")
            assert not app.home.waiting and not app.home.queue and not effects.exists()
            app.home.cancel.emit("clicked")

        def restored(app):
            assert app.home.editor.get_editable()
            assert not app.home.hint.get_visible() and app.home.compose.get_visible()
            assert not effects.exists()
            app.quit()

        journey(
            [binary, "--exact", "the_program_in_the_terminal", "--nocapture"],
            [
                (lambda app, _: app.window.get_mapped(), focus),
                (ready_to_type, paste_long),
                (has_text(draft), open_review),
                (lambda app, _: app.home.review_key and app.home.exposure, uncover_review, 150),
                (lambda app, _: app.home.review_key and app.home.review_area(), jump, 140),
                (lambda app, _: app.home.unread.get_sensitive(), missing, 550),
                (presented, moved),
                (lambda app, text: app.home.view["style"][1] > 15 and presented(app, text), cancel),
                (lambda app, text: not app.home.review_key and has_text(draft)(app, text), expire_answers),
                (lambda app, text: not app.home.review_key and has_text(draft)(app, text), restored, 140),
            ],
        )
        return

    def terminal_ready(app, text):
        return (app.home.view is None and app.terminal.get_mapped()
                and app.terminal.has_focus() and "draft 123" in text)

    def return_to_overview(app):
        # Require a fresh copy from the selection after the second handoff.
        app.window.get_clipboard().set("Waiting for the next copy")
        app.overview.emit("clicked")

    def verify_selection(app):
        draft = app.home.view["draft"]
        assert (draft["anchor"], draft["caret"]) == (0, 1), draft
        buf = app.home.editor.get_buffer()
        assert buf.get_iter_at_mark(buf.get_selection_bound()).get_offset() == 0
        assert buf.get_iter_at_mark(buf.get_insert()).get_offset() == 1
        assert app.home.view["controls"]["terminal"] == "session"
        assert app.home.editor.is_focus() and not app.home.resume.get_focus_on_click()
        app.home.resume.emit("clicked")

    journey(
        [binary, "--exact", "the_program_in_the_terminal", "--nocapture"],
        [
            (lambda app, _: app.window.get_mapped(), focus),
            (ready_to_type, paste_text),
            (has_text(snippet), lambda app: history(app, False)),
            (has_text(""), lambda app: history(app, True)),
            (has_text(snippet), make_narrow),
            (lambda app, text: has_text(snippet)(app, text) and not app.home.view["style"][6]
                               and app.home.info.get_width() > 0, widen),
            (lambda app, text: has_text(snippet)(app, text) and app.home.view["style"][6]
                               and app.home.info.get_width() > 0, filter_sessions),
            (menu_ready, choose_needs),
            (filtered(1), all_sessions),
            (menu_ready, choose_all),
            (filtered(0), empty_search),
            (lambda app, _: app.home.view["query"] == "no such session 723489", clear_search),
            (lambda app, _: not app.home.view["query"] and app.home.rows, find_session),
            (lambda app, _: app.home.current_results() and not app.home.view["waiting"]
                            and app.home.view["query"] == "flaky"
                            and app.home.rows and not app.home.waiting and not app.home.queue, select_result),
            (lambda app, _: app.home.view["selected"] is not None, use_link(2)),
            (lambda app, _: app.home.view["controls"]["page"] == 2, jump_to_session),
            (lambda app, _: app.home.view["controls"]["page"] == 1, use_link(0)),
            (lambda app, _: app.home.view["controls"]["page"] == 0, use_link(5)),
            (lambda app, _: app.home.view["controls"]["page"] == 5, review_usage),
            (lambda app, _: app.home.view["review"], cancel_usage),
            (lambda app, _: not app.home.view["review"] and not app.home.covered(), use_link(3)),
            (lambda app, _: len(app.home.view.get("requests", [])) == 4, choose_request),
            (lambda app, _: app.home.view["requests"][1]["selected"] and not app.home.covered(), select_heading),
            (lambda app, _: app.home.view["requests"][0]["selected"] and not app.home.covered(),
             lambda app: app.home.browse(None, app.home.packet["frame"], 6)),
            (lambda app, _: app.home.view["controls"]["page"] == 6 and app.home.can_travel(False), settings_back),
            (lambda app, _: app.home.view["controls"]["page"] == 3 and app.home.can_travel(True), request_forward),
            (lambda app, _: app.home.view["controls"]["page"] == 6 and app.home.can_travel(False), review_setting),
            (lambda app, _: app.home.view["review"], cancel_setting),
            (lambda app, _: not app.home.view["review"] and not app.home.covered(), open_missions),
            (lambda app, _: app.home.view.get("workers"), open_mission_detail),
            (lambda app, _: app.home.view.get("mission") == "m0", close_mission_detail),
            (lambda app, _: not app.home.view.get("mission"), open_report),
            (lambda app, _: app.home.view.get("mission") == "m2", close_report),
            (lambda app, _: not app.home.view.get("mission"), open_worker),
            (lambda app, _: app.home.view.get("worker"), back_to_missions),
            (lambda app, _: app.home.view.get("workers") and not app.home.view.get("worker"),
             return_to_session),
            (lambda app, _: app.home.showing_session(), copy_title),
            (copied("Fix"), copy_paragraph),
            (copied("Fix the flaky upload test"), find_in_reader),
            (lambda app, _: app.home.view["style"][1] > 15, pick_emoji),
            (copied("👩🏽‍💻"), verify_zoom),
            # Ctrl+Home, Shift+Right, and the terminal's Copy key. Only the range
            # changes. Wait for the copy to prove Home saw it before switching.
            (terminal_ready, lambda app: app.send(b"\x1b[1;5H\x1b[1;2C\x1b[99;6u")),
            (copied("d"), return_to_overview),
            (has_text(snippet), verify_selection),
            # The first Ctrl+C copies the returned selection. The next
            # clears the prompt. Only an empty prompt offers to quit.
            (terminal_ready, lambda app: app.send(b"\x03")),
            (copied("d"), lambda app: app.send(b"\x03\x03")),
            ("again to quit", lambda app: app.send(b"\x03")),
        ],
    )


if __name__ == "__main__":
    parts = {"--reopen": reopen, "--long-request": long_request, "--paste": paste, "--manager": slow_manager}
    if sys.argv[1:] and sys.argv[1] in parts:
        parts[sys.argv[1]](*sys.argv[2:])
        sys.exit(0)
    with tempfile.TemporaryDirectory() as home:
        os.environ["HOME"] = home
        check_request_receipts()
        if sys.argv[1:2] == ["--native"]:
            check_visit_scroll()
            binary = str(Path(sys.argv[2]).resolve())
            native(binary)
            for role in ("review", "writing", "several", "other", "article", "permission", "defaults", "queue"):
                subprocess.run([*THIS, "--native-" + role, binary], check=True, timeout=55)
        elif sys.argv[1:2] and sys.argv[1] in ("--native-review", "--native-writing", "--native-several", "--native-other", "--native-article", "--native-permission", "--native-defaults", "--native-queue"):
            native(str(Path(sys.argv[2]).resolve()), role=sys.argv[1].removeprefix("--native-"))
        elif len(sys.argv) > 1:
            check_screen(str(Path(sys.argv[1]).resolve()))
        else:
            check_host()
    print("Vapor desktop journey passed.")
