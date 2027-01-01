# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""A Linux window for the Vapor screen. The binary embeds this file."""

import json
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


class HomeChannel:
    """The extra pipes stay out of VTE input. Neither FD names a file on disk."""

    LIMIT = 8 << 20

    def __init__(self, receive, disconnected):
        self.receive = receive
        self.disconnected = disconnected
        self.reader = self.writer = self.source = self.sink = None
        self.inbox = bytearray()
        self.outbox = bytearray()

    def prepare(self):
        try:
            intents, self.writer = os.pipe2(os.O_CLOEXEC)
            try:
                self.reader, views = os.pipe2(os.O_CLOEXEC)
            except OSError:
                os.close(intents)
                raise
        except OSError:
            self.close()
            return ["VAPOR_DESKTOP_INTENTS=", "VAPOR_DESKTOP_VIEWS="], [], []
        os.set_blocking(self.reader, False)
        os.set_blocking(self.writer, False)
        self.source = GLib.io_add_watch(
            self.reader, GLib.PRIORITY_DEFAULT, GLib.IOCondition.IN | GLib.IOCondition.HUP, self.ready
        )
        env = []
        for name, fd in (("INTENTS", intents), ("VIEWS", views)):
            stat = os.fstat(fd)
            env.append(f"VAPOR_DESKTOP_{name}={stat.st_dev}:{stat.st_ino}")
        return env, [intents, views], [60, 61]

    def ready(self, *_):
        try:
            data = os.read(self.reader, 65536)
            if data:
                self.inbox.extend(data)
                while (at := self.inbox.find(b"\n")) >= 0:
                    if at == 0:  # Home returned to terminal mode and closed the channel.
                        raise ValueError("native channel closed")
                    if at >= self.LIMIT:
                        raise ValueError("oversized view")
                    self.receive(json.loads(self.inbox[:at]))
                    del self.inbox[:at + 1]
                if len(self.inbox) < self.LIMIT:
                    return True
        except BlockingIOError:
            return True
        except (OSError, KeyError, ValueError, TypeError, RecursionError):
            pass
        self.source = None
        self.close()
        self.disconnected()
        return False

    def send(self, message):
        if self.writer is None:
            return
        line = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode() + b"\n"
        if len(line) + len(self.outbox) > self.LIMIT:
            self.close()
            self.disconnected()
            return
        self.outbox.extend(line)
        if self.sink is None:
            self.sink = GLib.io_add_watch(
                self.writer, GLib.PRIORITY_DEFAULT, GLib.IOCondition.OUT | GLib.IOCondition.HUP, self.flush
            )

    def flush(self, *_):
        try:
            written = os.write(self.writer, self.outbox)
            del self.outbox[:written]
            if self.outbox:
                return True
        except BlockingIOError:
            return True
        except OSError:
            self.sink = None
            self.close()
            self.disconnected()
        self.sink = None
        return False

    def close(self):
        for watch in (self.source, self.sink):
            if watch is not None:
                GLib.source_remove(watch)
        for fd in (self.reader, self.writer):
            if fd is not None:
                os.close(fd)
        self.reader = self.writer = self.source = self.sink = None


def text_of(buffer):
    return buffer.get_text(*buffer.get_bounds(), True)


def splice(before, after):
    """A GTK cursor position is a grapheme boundary. Home checks it again."""
    start = 0
    while start < min(len(before), len(after)) and before[start] == after[start]:
        start += 1
    end = len(before)
    limit = len(after)
    while end > start and limit > start and before[end-1] == after[limit-1]:
        end -= 1
        limit -= 1
    original = Gtk.TextBuffer()
    original.set_text(before)
    a = original.get_iter_at_offset(start)
    b = original.get_iter_at_offset(end)
    if not a.is_cursor_position():
        a.backward_cursor_position()
        start = a.get_offset()
    if not b.is_cursor_position():
        b.forward_cursor_position()
        limit += b.get_offset() - end
        end = b.get_offset()
    return len(before[:start].encode()), len(before[:end].encode()), after[start:limit]


class Overview:
    """One inherited Home connection. GTK owns preedit, scrolling and native text selection."""

    def __init__(self, app):
        self.app = app
        self.channel = HomeChannel(self.receive, self.disconnect)
        self.packet = self.view = self.waiting = None
        self.next = 0
        self.queue = []
        self.rows = []
        self.row_widgets = []
        self.previous = ""
        self.marked = False
        self.refreshing = self.refused = False
        self.width = 0
        self.zoom = 100
        self.compact = True
        self.narrow_reader = False
        self.receipt = self.visible = self.last_style = None
        self.commit_source = self.report_source = None
        self.root = None
        self.reader_key = self.reader_id = None
        self.timer = None

    def connect(self):
        self.app.window.connect("notify::is-active", self.visibility)
        self.app.window.connect("map", self.visibility)
        self.app.window.connect("unmap", self.visibility)
        self.timer = GLib.timeout_add(175, self.resized)

    def close(self):
        for tag in (self.timer, self.report_source, self.commit_source):
            if tag is not None:
                GLib.source_remove(tag)
        self.channel.close()

    def disconnect(self):
        interrupted = self.unsaved()
        self.packet = self.view = self.waiting = None
        self.queue.clear()
        self.app.overview.set_visible(False)
        if interrupted and self.root:
            self.keep_draft()
            return
        self.app.stack.set_visible_child(self.app.terminal)
        self.app.terminal.grab_focus()

    def visibility(self, *_, force=False):
        window = self.app.window
        active = window.get_mapped() and window.is_active()
        if self.packet is not None and (force or self.visible != active):
            self.visible = active
            self.receipt = None
            self.enqueue({"op": "visible", "active": active})
            self.schedule_report()

    def metrics(self, op="resize"):
        self.width = max(1, self.app.window.get_width())
        self.enqueue({"op": op, "width": self.width, "zoom": self.zoom, "compact": self.compact})

    def resized(self):
        window = self.app.window
        if self.app.closing:
            return False
        if self.view is not None and window.get_mapped() and self.width != window.get_width():
            self.metrics()
        return True

    def enqueue(self, intent):
        if self.packet is None:
            return
        if self.queue and intent["op"] in ("search", "resize", "visible") and self.queue[-1]["op"] == intent["op"]:
            self.queue.pop()
        if len(self.queue) >= 32:
            self.refuse()
            return
        self.queue.append(intent)
        self.advance()

    def advance(self):
        if not self.queue or self.waiting or self.packet is None:
            return
        intent = self.queue.pop(0)
        if intent["op"] in ("replace", "undo", "terminal"):
            before = intent.pop("before", None)
            if self.view is None or (before is not None and self.view["draft"]["text"] != before):
                self.refuse()
                return
            intent["revision"] = self.packet["revision"]
        if intent["op"] == "terminal":
            intent["frame"] = self.packet["frame"]
        self.next += 1
        self.waiting = intent
        self.write(self.next, intent)

    def write(self, number, intent):
        self.channel.send({"v": 1, "id": number, "epoch": self.packet["epoch"], "intent": intent})

    def editing(self):
        choices = [self.waiting, *self.queue]
        return any(i and i["op"] in ("replace", "undo") for i in choices)

    def unsaved(self):
        return self.refused or self.editing() or self.marked or self.commit_source is not None

    def keep_draft(self):
        self.refused = True
        self.info.set_text("Unsaved. Copy the draft before restoring.")
        self.find.set_sensitive(False)
        self.resume.set_sensitive(False)
        self.go.set_sensitive(False)
        self.editor.set_editable(False)
        self.review.set_label("Restore saved draft")
        self.review.set_sensitive(True)

    def refuse(self):
        self.refused = True
        self.queue.clear()
        if self.root:
            self.refresh()

    def receive(self, packet):
        if packet["v"] != 1:
            raise ValueError("unexpected desktop version")
        fresh = self.packet is None or self.packet["epoch"] != packet["epoch"]
        if fresh:
            self.refused = self.unsaved()
            self.queue.clear()
            self.next = 0
            self.waiting = None
            self.visible = None
        elif self.packet["ack"] > packet["ack"] or self.packet["frame"] > packet["frame"]:
            return
        self.packet = packet
        if self.waiting is not None and packet["ack"] == self.next:
            if packet["error"] and self.waiting["op"] in ("replace", "undo"):
                self.refused = True
                self.queue.clear()
            self.waiting = None
        previous = self.view
        self.view = packet["overview"]
        self.app.overview.set_visible(self.view is None)
        if self.view is not None:
            if self.root is None:
                self.build()
            self.refresh(restore_selection=fresh or previous is None)
            if previous is None:
                self.app.stack.set_visible_child(self.root)
                self.editor.grab_focus() if self.editor.get_editable() else self.find.grab_focus()
        elif self.unsaved() and self.root:
            self.waiting = None
            self.queue.clear()
            self.keep_draft()
        elif previous is not None:
            self.app.stack.set_visible_child(self.app.terminal)
            self.app.terminal.grab_focus()
            self.visibility(force=True)
        if fresh:
            self.visibility(force=True)
            self.metrics("overview")
        self.advance()

    def build(self):
        self.root = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.root.add_css_class("vapor-home")
        self.app.stack.add_named(self.root, "overview")
        self.style = Gtk.CssProvider()
        Gtk.StyleContext.add_provider_for_display(
            self.app.window.get_display(), self.style, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
        )
        bar = Gtk.Box(spacing=6)
        self.root.append(bar)

        def button(parent, title, action, help_text=None):
            control = Gtk.Button(label=title)
            if help_text:
                control.set_tooltip_text(help_text)
            control.connect("clicked", lambda *_: action())
            parent.append(control)
            return control

        self.find = Gtk.SearchEntry()
        self.find.set_property("placeholder-text", "Find sessions")
        self.find.set_hexpand(True)
        self.find.connect("search-changed", self.search)
        bar.append(self.find)
        self.back = button(bar, "Sessions", self.sessions)
        self.home = button(bar, "Summary", self.summary)
        self.smaller = button(bar, "A−", lambda: self.scale(-10), "Decrease text size")
        self.larger = button(bar, "A+", lambda: self.scale(10), "Increase text size")
        self.spacing = button(bar, "Roomier", self.density, "Change row spacing")
        self.resume = button(bar, "Terminal", lambda: self.terminal("resume"))
        self.panes = Gtk.Box(spacing=8, vexpand=True)
        self.root.append(self.panes)
        self.list = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
        self.list.add_css_class("navigation-sidebar")
        self.list.connect("row-activated", self.read_row)
        self.list.connect("row-selected", self.read_row)

        def scroll(child, parent):
            box = Gtk.ScrolledWindow()
            box.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            box.set_child(child)
            parent.append(box)
            return box

        self.sidebar = scroll(self.list, self.panes)
        self.sidebar.get_vadjustment().connect("value-changed", self.schedule_report)
        self.sidebar.get_vadjustment().connect("changed", self.schedule_report)

        def text_view(description):
            control = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, hexpand=True)
            control.set_left_margin(12)
            control.set_right_margin(12)
            control.set_top_margin(8)
            control.set_bottom_margin(8)
            control.update_property([Gtk.AccessibleProperty.LABEL], [description])
            return control

        self.reader = text_view("Session reader")
        self.reader.set_editable(False)
        self.transcript = scroll(self.reader, self.panes)
        self.editor = text_view("New session prompt")
        self.editor.add_css_class("composer")
        self.editor.connect("preedit-changed", self.preedit)
        buffer = self.editor.get_buffer()
        if hasattr(buffer, "set_enable_undo"):
            buffer.set_enable_undo(False)
        buffer.connect("changed", self.changed)
        self.compose = scroll(self.editor, self.root)
        self.compose.set_size_request(-1, 90)
        foot = Gtk.Box(spacing=6)
        self.root.append(foot)
        self.go = Gtk.MenuButton(label="Go to")
        foot.append(self.go)
        choices = Gtk.Popover()
        self.go.set_popover(choices)
        options = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=3)
        choices.set_child(options)
        for name, route in (("Needs you", "requests"), ("Missions", "missions"),
                            ("Usage", "usage"), ("Selected session", "session")):
            button(options, name, lambda route=route: (choices.popdown(), self.terminal(route)))
        self.info = Gtk.Label(hexpand=True, xalign=0, ellipsize=Pango.EllipsizeMode.MIDDLE)
        foot.append(self.info)
        self.review = button(foot, "Review in terminal", self.review_or_restore)
        keys = Gtk.EventControllerKey()
        keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        keys.connect("key-pressed", self.shortcut)
        self.root.add_controller(keys)

    def scale(self, delta):
        self.zoom = min(200, max(100, self.zoom + delta))
        self.metrics()

    def density(self):
        self.compact = not self.compact
        self.metrics()

    def search(self, field):
        if not self.refreshing and self.view and field.get_text() != self.view["query"]:
            self.enqueue({"op": "search", "query": field.get_text()})

    def sessions(self):
        self.narrow_reader = False
        self.flow()
        self.find.grab_focus()

    def read_row(self, _box, row):
        if self.refreshing or self.marked or row is None or self.view is None:
            return
        selected = self.rows[row.get_index()]["id"]
        self.narrow_reader = True
        if self.view["selected"] == selected:
            self.flow()
            return
        if self.waiting and self.waiting.get("session") == selected:
            return
        self.enqueue({"op": "read", "frame": self.packet["frame"], "session": selected})

    def preedit(self, _, marked):
        self.marked = bool(marked)
        if not self.marked:
            self.changed()

    def changed(self, *_):
        if not self.refreshing and not self.marked and self.commit_source is None:
            self.commit_source = GLib.idle_add(self.commit)

    def commit(self):
        self.commit_source = None
        if self.refused or self.marked or not self.view or not self.view["draft"]["editable"]:
            return False
        text = text_of(self.editor.get_buffer())
        if self.previous == text:
            return False
        if len(text.encode()) > 1 << 20:
            self.refuse()
            return False
        old = self.previous
        self.previous = text
        anchor, caret, insert = splice(old, text)
        self.enqueue({"op": "replace", "before": old, "anchor": anchor, "caret": caret,
                      "insert": insert, "typing": len(insert) == 1})
        return False

    def review_or_restore(self):
        if self.refused:
            self.refused = False
            if not self.app.pid:
                self.app.quit()
            elif not self.view:
                self.app.stack.set_visible_child(self.app.terminal)
                self.app.terminal.grab_focus()
                self.visibility(force=True)
            else:
                self.refresh()
        else:
            self.terminal("prompt")

    def terminal(self, route):
        if self.marked or self.refused or not self.view:
            return
        self.finish_edit()
        buffer = self.editor.get_buffer()
        before = text_of(buffer)

        def offset(mark):
            return len(before[:buffer.get_iter_at_mark(mark).get_offset()].encode())

        self.enqueue({"op": "terminal", "before": before, "route": route,
                      "anchor": offset(buffer.get_selection_bound()), "caret": offset(buffer.get_insert())})

    def finish_edit(self):
        if self.commit_source is not None:
            GLib.source_remove(self.commit_source)
            self.commit()

    def shortcut(self, controller, key, code, state):
        mods = state & Gtk.accelerator_get_default_mod_mask()
        ctrl = Gdk.ModifierType.CONTROL_MASK
        shift = Gdk.ModifierType.SHIFT_MASK
        if self.marked or mods not in (ctrl, ctrl | shift):
            return False
        if key in (Gdk.KEY_z, Gdk.KEY_Z, Gdk.KEY_y) and self.editor.has_focus():
            if self.editor.get_editable():
                self.finish_edit()
                self.enqueue({"op": "undo", "redo": bool(mods & shift) or key == Gdk.KEY_y})
        elif key in (Gdk.KEY_plus, Gdk.KEY_equal, Gdk.KEY_minus):
            self.scale(-10 if key == Gdk.KEY_minus else 10)
        elif key == Gdk.KEY_f:
            self.sessions()
        else:
            return False
        return True

    def summary(self):
        self.narrow_reader = True
        if self.view["selected"] is not None:
            self.enqueue({"op": "read", "session": None, "frame": self.packet["frame"]})
        else:
            self.flow()

    def flow(self):
        width = self.view["style"][6]
        narrow = width == 0
        detail = narrow and self.narrow_reader
        self.sidebar.set_visible(not detail)
        self.transcript.set_visible(not narrow or detail)
        self.sidebar.set_size_request(width or -1, -1)
        self.sidebar.set_hexpand(narrow)
        self.back.set_visible(detail)
        self.home.set_visible(not detail and (narrow or self.view["selected"] is not None))
        self.schedule_report()

    def render_rows(self):
        rows = self.view["rows"]
        if self.rows != rows:
            adjustment = self.sidebar.get_vadjustment()
            top = self.list.get_row_at_y(int(adjustment.get_value()))
            anchor = None if not top else self.rows[top.get_index()]["id"]
            self.rows = rows
            while len(self.row_widgets) > len(rows):
                self.list.remove(self.row_widgets.pop()[0])
            for index, data in enumerate(rows):
                if index == len(self.row_widgets):
                    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
                    box.add_css_class("session")
                    labels = []
                    for role in ("title", "meta"):
                        label = Gtk.Label(xalign=0, ellipsize=Pango.EllipsizeMode.END)
                        label.add_css_class("session-" + role)
                        labels.append(label)
                        box.append(label)
                    row = Gtk.ListBoxRow(child=box)
                    self.row_widgets.append((row, *labels))
                    self.list.append(row)
                row, title, meta = self.row_widgets[index]
                title.set_text(data["title"])
                meta.set_text(f'{data["status"]}  ·  {data["client"]}')
                row.set_tooltip_text(data["folder"])
                if anchor and data["id"] == anchor:
                    def restore(_, __, row=row):
                        if row.get_parent() is not None:
                            adjustment.set_value(row.get_allocation().y)
                        return False
                    self.sidebar.add_tick_callback(restore)
        selected = self.view["selected"]
        row = next((w[0] for w, d in zip(self.row_widgets, rows) if d["id"] == selected), None)
        self.list.select_row(row)

    def render_reader(self):
        view = self.view
        selected = view["selected"]
        key = (view["style"], selected, view["reader"])
        if key == self.reader_key:
            return
        self.reader_key = key
        same = self.reader_id == selected
        self.reader_id = selected
        old = self.reader.get_buffer()
        scroll = self.transcript.get_vadjustment()
        offset = scroll.get_value() if same else 0
        buffer = Gtk.TextBuffer()
        heading, body, title, small, code = view["style"][:5]
        weight = (600, 400, 600, 500, 400)
        sizes = (heading, body, title, small, code)
        tags = {}
        for paragraph in view["reader"]:
            role, gap = paragraph["role"], paragraph["gap"]
            if not 0 <= role < len(sizes) or not 0 <= gap <= 32:
                raise ValueError("unknown paragraph")
            if (role, gap) not in tags:
                extra = dict(family="monospace") if role == 4 else {}
                tags[role, gap] = buffer.create_tag(None, size_points=float(sizes[role]),
                    weight=weight[role], pixels_below_lines=gap, **extra)
            buffer.insert_with_tags(buffer.get_end_iter(), paragraph["text"] + "\n", tags[role, gap])
        buffer.place_cursor(buffer.get_start_iter())
        bounds = old.get_selection_bounds()
        if same and bounds:
            part = old.get_text(*bounds, True)
            value = text_of(buffer)
            start = bounds[0].get_offset()
            if not value.startswith(part, start):
                start = value.find(part)
            if start >= 0:
                buffer.select_range(buffer.get_iter_at_offset(start + len(part)), buffer.get_iter_at_offset(start))
        self.reader.set_buffer(buffer)
        scroll.set_value(offset)

    def refresh(self, *, restore_selection=False):
        view = self.view
        if view is None:
            return
        self.refreshing = True
        try:
            style = view["style"]
            if style != self.last_style:
                self.last_style = style
                _, body, title, meta, _, pad, _, _ = style
                css = f"""
                .vapor-home {{ background: @theme_bg_color; color: @theme_fg_color; padding: 10px; }}
                .vapor-home .session {{ padding: {pad}px 5px; }}
                .vapor-home .session-title {{ font-size: {title}pt; font-weight: 600; }}
                .vapor-home .session-meta {{ font-size: {meta}pt; }}
                .vapor-home .composer {{ font-size: {body}pt; }}
                """
                self.style.load_from_data(css.encode())
            self.smaller.set_sensitive(self.zoom > 100)
            self.larger.set_sensitive(self.zoom < 200)
            self.spacing.set_label("Roomier" if self.compact else "Compact")
            self.flow()
            self.render_rows()
            self.render_reader()
            draft = view["draft"]
            route = "  ·  ".join(x for x in (draft["model"], draft["folder"]) if x)
            count = f'{len(self.rows)} of {view["total"]}' if view["query"] else str(len(self.rows))
            status = f"{count} sessions" if view["connected"] else "Offline · Saved view"
            message = f"{status}   {route}"
            if self.packet["error"]:
                message = "The view changed. Check it and try again."
            if self.refused:
                message = "Unsaved. Copy the draft before restoring."
            self.info.set_text(message)
            self.info.set_tooltip_text(message)
            self.find.set_sensitive(not self.refused)
            self.editor.set_editable(draft["editable"] and not self.refused)
            enabled = draft["editable"] and view["connected"]
            self.review.set_sensitive(self.refused or enabled)
            self.review.set_label("Restore saved draft" if self.refused else "Review in terminal")
            self.go.set_sensitive(enabled and not self.refused)
            self.resume.set_sensitive(not self.refused)
            if not (self.editing() or self.marked or self.refused or self.commit_source is not None):
                buffer = self.editor.get_buffer()
                text = draft["text"]
                if self.previous != text or text_of(buffer) != text:
                    self.previous = text
                    buffer.set_text(text)
                    restore_selection = True
                if restore_selection:
                    def point(key):
                        return buffer.get_iter_at_offset(len(text.encode()[:draft[key]].decode()))
                    buffer.select_range(point("caret"), point("anchor"))
                    self.editor.scroll_mark_onscreen(buffer.get_insert())
        finally:
            self.refreshing = False
        self.schedule_report()

    def schedule_report(self, *_):
        if self.report_source is None and self.view and self.visible and not self.app.closing:
            self.report_source = GLib.idle_add(self.report)

    def report(self):
        self.report_source = None
        if not self.visible or not self.view or not self.view["connected"] or not self.root.get_mapped():
            return False
        seen = []
        if self.sidebar.get_mapped():
            scroll = self.sidebar.get_vadjustment()
            lo = scroll.get_value()
            hi = lo + scroll.get_page_size()
            for data, (row, *_) in zip(self.rows, self.row_widgets):
                area = row.get_allocation()
                if area.y >= hi or len(seen) == 512:
                    break
                if area.y + area.height > lo:
                    seen.append(data["id"])
        reader = self.view["selected"] if self.transcript.get_mapped() else None
        receipt = (self.packet["frame"], seen, reader)
        if self.receipt != receipt:
            self.receipt = receipt
            self.write(0, {"op": "presented", "frame": receipt[0], "rows": seen, "reader": reader})
        return False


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
        self.home = Overview(self)
        self.confirm_close = None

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
        self.window.connect("close-request", self.close_request)
        self.style = Gtk.CssProvider()
        self.style.load_from_data(b"window.vapor { background-color: #16161a; }")
        Gtk.StyleContext.add_provider_for_display(
            self.window.get_display(), self.style, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
        )
        self.window.set_default_size(1104, 740)
        bar = Gtk.HeaderBar()
        self.window.set_titlebar(bar)
        self.search = Gtk.Button(icon_name="system-search-symbolic", sensitive=False)
        self.search.set_tooltip_text("Find a session (Ctrl+F)")
        self.search.connect("clicked", lambda *_: self.home.sessions() if self.home.view else self.send(b"\x06"))
        self.overview = Gtk.Button(label="Overview", visible=False)
        self.overview.connect("clicked", lambda *_: self.home.metrics("overview"))
        bar.pack_start(self.overview)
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
        self.stack = Gtk.Stack(hhomogeneous=False, vhomogeneous=False)
        self.stack.add_named(term, "terminal")
        self.window.set_child(self.stack)
        self.home.connect()
        self.window.present()
        term.grab_focus()
        self.motion = DesktopMotion(term)
        self.copies = DesktopCopies(term)
        channels = zip(self.motion.prepare(), self.copies.prepare(), self.home.channel.prepare())
        env, pipes, targets = (motion + copies + native for motion, copies, native in channels)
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

    def close_request(self, window):
        if not self.home.unsaved():
            return False
        if self.confirm_close is not None:
            self.confirm_close.present()
            return True
        prompt = Gtk.MessageDialog(
            transient_for=window, modal=True, message_type=Gtk.MessageType.WARNING,
            text="Your draft has unsaved changes.",
            secondary_text="Wait for Vapor to save the draft or copy it before quitting.",
        )
        self.confirm_close = prompt
        prompt.add_button("Return to draft", Gtk.ResponseType.CANCEL)
        prompt.add_button("Quit anyway", Gtk.ResponseType.ACCEPT)
        prompt.set_default_response(Gtk.ResponseType.CANCEL)

        def response(dialog, result):
            dialog.destroy()
            self.confirm_close = None
            if result == Gtk.ResponseType.ACCEPT:
                self.quit()

        prompt.connect("response", response)
        prompt.present()
        return True

    def do_shutdown(self):
        self.closing = True
        self.home.close()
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
        self.search.set_sensitive(True)

    def child_exited(self, term, status):
        self.pid = None
        if self.home.unsaved() and self.home.root:
            self.home.disconnect()
            self.home.review.set_label("Close window")
            self.home.info.set_text("Screen closed. Copy the draft before closing this window.")
            return
        if status:
            self.failure = "The Vapor screen closed unexpectedly. Run vapor --here to see the error."
        self.quit()

    def send(self, data):
        if self.pid and self.home.view is None:
            self.terminal.grab_focus()
            self.terminal.feed_child(data)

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
