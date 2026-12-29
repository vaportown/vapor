# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""A Linux window for the Vapor screen. The binary embeds this file."""

import os
import sys

try:
    import gi

    gi.require_version("Gtk", "4.0")
    gi.require_version("Gdk", "4.0")
    gi.require_version("Vte", "3.91")
    from gi.repository import Gdk, GLib, Gtk, Pango, Vte
except (ImportError, ValueError):
    sys.exit(
        "Vapor needs GTK 4, PyGObject, and VTE for GTK 4. "
        "On Ubuntu, install python3-gi and gir1.2-vte-3.91. "
        "You can open the screen in this terminal with vapor --here."
    )


# The --here child reserves descriptor 63 for the read end of this pipe.
# Keep updates out of the PTY, including while it belongs to an editor.
class DesktopMotion:
    def __init__(self, terminal):
        self.terminal = terminal
        self.settings = terminal.get_settings()
        self.writer = None
        self.watches = []
        self.has_preference = self.settings.find_property("gtk-interface-reduced-motion") is not None
        self.last = self.reduced()

    def reduced(self):
        return (
            not self.terminal.get_mapped()
            or not self.settings.get_property("gtk-enable-animations")
            or (self.has_preference and self.settings.get_property("gtk-interface-reduced-motion")
                == Gtk.ReducedMotion.REDUCE)
        )

    def prepare(self):
        env = [f"VAPOR_DESKTOP_REDUCE_MOTION={int(self.last)}"]
        if not os.environ.get("VAPOR_REDUCE_MOTION"):
            try:
                reader, self.writer = os.pipe2(os.O_CLOEXEC | os.O_NONBLOCK)
            except OSError:
                pass
            else:
                stat = os.fstat(reader)
                env.append(f"VAPOR_DESKTOP_MOTION_PIPE={stat.st_dev}:{stat.st_ino}")
                self.watch(self.settings, "notify::gtk-enable-animations")
                if self.has_preference:
                    self.watch(self.settings, "notify::gtk-interface-reduced-motion")
                self.watch(self.terminal, "map")
                self.watch(self.terminal, "unmap")
                return env, [reader], [63]
        return env + ["VAPOR_DESKTOP_MOTION_PIPE="], [], []

    def watch(self, obj, name):
        self.watches.append((obj, obj.connect(name, self.changed)))

    def changed(self, *_):
        reduced = self.reduced()
        if self.writer is None or reduced == self.last:
            return
        try:
            os.write(self.writer, b"1" if reduced else b"0")
            self.last = reduced
        except OSError:
            self.close()

    def close(self):
        for obj, handle in self.watches:
            obj.disconnect(handle)
        self.watches.clear()
        if self.writer is not None:
            os.close(self.writer)
            self.writer = None


# The --here child reserves descriptor 62 for the write end of this pipe. VTE ignores the request
# with which a program in it would set the clipboard. Each text ends with a NUL.
class DesktopCopies:
    def __init__(self, terminal):
        self.terminal = terminal
        self.reader = None
        self.source = None
        self.text = b""

    def prepare(self):
        try:
            self.reader, writer = os.pipe2(os.O_CLOEXEC | os.O_NONBLOCK)
        except OSError:
            return ["VAPOR_DESKTOP_COPY_PIPE="], [], []
        self.source = GLib.io_add_watch(
            self.reader, GLib.PRIORITY_DEFAULT, GLib.IOCondition.IN | GLib.IOCondition.HUP, self.ready
        )
        stat = os.fstat(writer)
        return [f"VAPOR_DESKTOP_COPY_PIPE={stat.st_dev}:{stat.st_ino}"], [writer], [62]

    def ready(self, *_):
        if not self.read():
            self.source = None
        return self.source is not None

    def read(self):
        """Copy what has arrived. False once the screen has closed the pipe."""
        while True:
            try:
                part = os.read(self.reader, 65536)
            except BlockingIOError:
                return True
            except OSError:
                part = b""
            if not part:
                return False
            *whole, self.text = (self.text + part).split(b"\0")
            if whole:
                # As bytes. A long string that GTK converts itself doesn't reach other programs on
                # X11.
                text = GLib.Bytes.new(whole[-1].decode(errors="replace").encode())
                self.terminal.get_clipboard().set_content(
                    Gdk.ContentProvider.new_for_bytes("text/plain;charset=utf-8", text)
                )

    def close(self):
        if self.reader is None:
            return
        if self.source is not None:
            GLib.source_remove(self.source)
            self.read()  # Somebody can copy and quit right away.
        os.close(self.reader)
        self.reader = self.source = None


class Desktop(Gtk.Application):
    def __init__(self, command):
        super().__init__(application_id="town.vapor.Desktop")
        self.command = command
        self.window = None
        self.terminal = None
        self.failure = None
        self.pid = None
        self.motion = None
        self.copies = None
        self.closing = False

    def do_activate(self):
        if self.closing:
            return
        if self.window:
            self.window.present()
            return
        # Use the terminal's own background under the padding. Window controls
        # and the header follow the platform theme.
        self.window = Gtk.ApplicationWindow(application=self, title="Vapor")
        self.window.add_css_class("vapor")
        self.style = Gtk.CssProvider()
        self.style.load_from_data(b"window.vapor { background-color: #16161a; }")
        Gtk.StyleContext.add_provider_for_display(
            self.window.get_display(), self.style, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
        )
        self.window.set_default_size(1104, 740)
        bar = Gtk.HeaderBar()
        self.window.set_titlebar(bar)
        self.preview = Gtk.Button(label="Session rows", sensitive=False)
        self.preview.set_tooltip_text("Preview session rows (Ctrl+O)")
        self.preview.connect("clicked", self.open_preview)
        bar.pack_start(self.preview)
        self.search = Gtk.Button(icon_name="system-search-symbolic", sensitive=False)
        self.search.set_tooltip_text("Find a session (Ctrl+F)")
        self.search.connect("clicked", lambda *_: self.send(b"\x06"))
        bar.pack_end(self.search)
        term = Vte.Terminal()
        self.terminal = term
        term.set_font(Pango.FontDescription.from_string("Monospace 12"))
        ink, paper = Gdk.RGBA(), Gdk.RGBA()
        ink.parse("#ececef")
        paper.parse("#16161a")
        term.set_color_foreground(ink)
        term.set_color_background(paper)
        term.set_scrollback_lines(0)
        term.set_size(40, 20)
        term.set_hexpand(True)
        term.set_vexpand(True)
        term.set_margin_top(8)
        term.set_margin_bottom(8)
        term.set_margin_start(10)
        term.set_margin_end(10)
        term.connect("child-exited", self.child_exited)
        keys = Gtk.EventControllerKey()
        keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        keys.connect("key-pressed", self.shortcut)
        term.add_controller(keys)
        self.window.set_child(term)
        self.window.present()
        term.grab_focus()
        self.motion = DesktopMotion(term)
        self.copies = DesktopCopies(term)
        both = zip(self.motion.prepare(), self.copies.prepare())
        env, pipes, targets = (motion + copies for motion, copies in both)
        # VTE takes ownership of the pipes, including on launch failure.
        term.spawn_with_fds_async(
            Vte.PtyFlags.DEFAULT,
            os.getcwd(),
            self.command,
            env,
            pipes,
            targets,
            GLib.SpawnFlags.DEFAULT,
            None,
            None,
            -1,
            None,
            self.started,
            None,
        )

    def do_shutdown(self):
        self.closing = True
        if self.motion:
            self.motion.close()
            self.copies.close()
        if self.window:
            # GTK can wait ten seconds for a clipboard manager. Don't keep a dead window on screen,
            # and let a new launch open its own.
            self.window.set_visible(False)
            if bus := self.get_dbus_connection():
                try:
                    bus.call_sync(
                        "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                        "ReleaseName", GLib.Variant("(s)", (self.get_application_id(),)),
                        None, 0, 1000, None,
                    )
                except GLib.Error:
                    pass
                # A launch right before that is still on its way here. Later, GTK would crash on it.
                while GLib.MainContext.default().iteration(False):
                    pass
        Gtk.Application.do_shutdown(self)

    def started(self, term, pid, error, *_):
        if error:
            self.failure = "Couldn’t start Vapor. Run vapor --here to check your installation."
            self.quit()
            return
        self.pid = pid
        self.preview.set_sensitive(True)
        self.search.set_sensitive(True)

    def child_exited(self, term, status):
        self.pid = None
        if status:
            self.failure = "The Vapor screen closed unexpectedly. Run vapor --here to see the error."
        self.quit()

    def send(self, data):
        if self.pid:
            self.terminal.grab_focus()
            self.terminal.feed_child(data)

    def open_preview(self, *_):
        self.send(b"\x0f")

    def shortcut(self, controller, key, code, state):
        mods = state & Gtk.accelerator_get_default_mod_mask()
        if mods != Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK:
            return False
        if key in (Gdk.KEY_C, Gdk.KEY_c):
            if self.terminal.get_has_selection():
                self.terminal.copy_clipboard_format(Vte.Format.TEXT)
        elif key in (Gdk.KEY_V, Gdk.KEY_v):
            self.terminal.paste_clipboard()
        else:
            return False
        return True


if __name__ == "__main__":
    if not os.environ.get("WAYLAND_DISPLAY") and not os.environ.get("DISPLAY"):
        sys.exit("No graphical display. Run vapor --here in this terminal.")
    app = Desktop([sys.argv[1], "--here"])
    status = app.run(["vapor"])
    sys.exit(app.failure or status)
