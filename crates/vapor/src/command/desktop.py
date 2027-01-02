# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""A Linux window for the Vapor screen. The binary embeds this file."""

import json
import math
import os
import sys
import unicodedata

try:
    import gi

    gi.require_version("Gtk", "4.0")
    gi.require_version("Gdk", "4.0")
    gi.require_version("Vte", "3.91")
    from gi.repository import Gdk, Gio, GLib, Gtk, Pango, Vte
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
            return ["VAPOR_DESKTOP_INTENTS=", "VAPOR_DESKTOP_VIEWS=", "VAPOR_DESKTOP_DELIVERY=", "VAPOR_DESKTOP_SETUP="], [], []
        os.set_blocking(self.reader, False)
        os.set_blocking(self.writer, False)
        self.source = GLib.io_add_watch(
            self.reader, GLib.PRIORITY_DEFAULT, GLib.IOCondition.IN | GLib.IOCondition.HUP, self.ready
        )
        env = []
        for name, fd in (("INTENTS", intents), ("VIEWS", views)):
            stat = os.fstat(fd)
            env.append(f"VAPOR_DESKTOP_{name}={stat.st_dev}:{stat.st_ino}")
            if name == "VIEWS":
                env.append(f"VAPOR_DESKTOP_DELIVERY={stat.st_dev}:{stat.st_ino}")
                env.append(f"VAPOR_DESKTOP_SETUP={stat.st_dev}:{stat.st_ino}")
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


def reader_match(buffer, query, current=None, previous=False):
    """Search the original text with GTK's Unicode folding and cursor boundaries."""
    if not query:
        return None, False

    def search(span):
        flags = Gtk.TextSearchFlags.CASE_INSENSITIVE
        if previous:
            at = buffer.get_iter_at_offset(span[0]) if span else buffer.get_end_iter()
            return at.backward_search(query, flags, None)
        at = buffer.get_iter_at_offset(span[1]) if span else buffer.get_start_iter()
        return at.forward_search(query, flags, None)

    found = search(current)
    wrapped = not found and current is not None
    if wrapped:
        found = search(None)
    if not found:
        return None, False
    start, end = found
    if not start.is_cursor_position():
        start.backward_cursor_position()
    if not end.is_cursor_position():
        end.forward_cursor_position()
    return (start.get_offset(), end.get_offset()), wrapped


class ReaderFind:
    """Find within the visible reader without changing Home or the user's selection."""

    def __init__(self, reader, composition_changed=None):
        self.reader = reader
        self.composition_changed = composition_changed
        self.bar = Gtk.Box(spacing=4, visible=False)
        self.field = Gtk.SearchEntry(hexpand=True)
        self.field.set_property("placeholder-text", "Find in reader")
        self.field.update_property([Gtk.AccessibleProperty.LABEL], ["Find in reader"])
        self.field.set_tooltip_text("Return finds the next match. Shift Return finds the previous match. Escape closes Find.")
        self.result = Gtk.Label()
        self.match = None
        self.composing = False
        self.bar.append(self.field)
        self.bar.append(self.result)
        self.previous = self.button("↑", "Previous match (Ctrl Shift G)", lambda _: self.move(True))
        self.next = self.button("↓", "Next match (Ctrl G)", lambda _: self.move())
        self.button("Done", "Close Find", lambda _: self.close(True))
        self.field.connect("changed", self.changed)
        self.field.connect("activate", lambda _: self.move())
        self.field.connect("stop-search", lambda _: self.close(True))
        delegate = self.field.get_delegate()
        if isinstance(delegate, Gtk.Text):
            delegate.connect("preedit-changed", self.preedit)
        self.invalidate()

    def button(self, label, help_text, action):
        button = Gtk.Button(label=label)
        button.set_tooltip_text(help_text)
        button.update_property([Gtk.AccessibleProperty.LABEL], [help_text])
        self.bar.append(button)
        button.connect("clicked", action)
        return button

    def preedit(self, _, marked):
        self.composing = bool(marked)
        if self.composition_changed:
            self.composition_changed()

    def open(self):
        self.bar.set_visible(True)
        delegate = self.field.get_delegate()
        if isinstance(delegate, Gtk.Text):
            delegate.grab_focus_without_selecting()
        else:
            self.field.grab_focus()

    def close(self, focus=False):
        if not self.bar.get_visible() or (focus and self.composing):
            return
        if focus:
            self.reader.grab_focus()
        self.bar.set_visible(False)
        if self.composing:
            self.preedit(None, "")
        self.field.set_text("")
        self.invalidate()

    def highlight(self, match):
        # A programmatic selection can replace the user's PRIMARY on Linux.
        buffer = self.reader.get_buffer()
        tag = buffer.get_tag_table().lookup("reader-find")
        if tag and self.match:
            buffer.remove_tag(tag, *(buffer.get_iter_at_offset(n) for n in self.match))
        self.match = match
        if match:
            if tag is None:
                tag = buffer.create_tag("reader-find", background="#ffdc74", foreground="#201900")
            buffer.apply_tag(tag, *(buffer.get_iter_at_offset(n) for n in match))

    def invalidate(self):
        self.highlight(None)
        self.result.set_text("")
        for button in (self.previous, self.next):
            button.set_sensitive(bool(self.field.get_text()))

    def changed(self, _):
        if not self.composing:
            self.invalidate()
            self.move()

    def move(self, previous=False):
        query = self.field.get_text()
        if not query or not self.bar.get_visible() or self.composing:
            return
        buffer = self.reader.get_buffer()
        match, wrap = reader_match(buffer, query, self.match, previous)
        self.highlight(match)
        for button in (self.previous, self.next):
            button.set_sensitive(self.match is not None)
        if self.match is None:
            self.result.set_text("No match")
            return
        start = buffer.get_iter_at_offset(self.match[0])
        self.reader.scroll_to_iter(start, 0.08, False, 0.0, 0.0)
        self.result.set_text("Wrapped" if wrap else "Found")

    def shortcut(self, key, mods):
        if not self.bar.get_visible() or self.composing:
            return False
        ctrl = Gdk.ModifierType.CONTROL_MASK
        shift = Gdk.ModifierType.SHIFT_MASK
        if key == Gdk.KEY_Escape and not mods:
            self.close(True)
        elif key in (Gdk.KEY_g, Gdk.KEY_G) and mods in (ctrl, ctrl | shift):
            self.move(bool(mods & shift))
        elif key in (Gdk.KEY_Return, Gdk.KEY_KP_Enter) and mods == shift and self.field.get_focus_child():
            self.move(True)
        else:
            return False
        return True


def reader_runs(paragraph):
    """Convert Home's ordered source bytes to GTK character offsets in one pass."""
    runs = paragraph.get("runs")
    role = paragraph["role"]
    if not runs or not isinstance(runs, list) or len(runs) > 256 or role not in (1, 4):
        return []
    allowed = range(1, 6) if role == 1 else range(6, 9)
    source = paragraph["text"].encode("utf-8")
    result = []
    offset = units = 0
    for run in runs:
        if not isinstance(run, list) or len(run) != 3 or any(type(n) is not int for n in run):
            return []
        start, end, style = run
        if not offset <= start < end <= len(source) or style not in allowed:
            return []
        try:
            first = units + len(source[offset:start].decode("utf-8"))
            units = first + len(source[start:end].decode("utf-8"))
        except UnicodeDecodeError:
            return []
        result.append((first, units, style))
        offset = end
    return result


def reader_styles(buffer, sizes):
    """Overlay the existing selectable text. No markup or links come from these tags."""
    heading, body, _, _, code = sizes
    tag = buffer.create_tag
    def tint(value):
        color = Gdk.RGBA()
        color.parse(value)
        return color

    fixed = dict(family="monospace", size_points=text_points(code))
    return {
        1: tag("reader-heading", size_points=text_points(heading), weight=600),
        2: tag("reader-section", size_points=text_points((heading + body) / 2), weight=600),
        3: tag("reader-listing", **fixed, background_rgba=tint("rgba(125,125,125,0.12)")),
        4: tag("reader-code", **fixed, background_rgba=tint("rgba(125,125,125,0.2)")),
        5: tag("reader-strong", weight=600),
        6: tag("reader-add", background_rgba=tint("rgba(46,194,126,0.16)")),
        7: tag("reader-remove", background_rgba=tint("rgba(224,65,75,0.14)")),
        8: tag("reader-failure", weight=600, background_rgba=tint("rgba(255,163,38,0.18)")),
    }


def page_actions(view):
    links = view.get("links", [])
    page = view.get("controls", {}).get("page")
    if "actions" not in view:
        if links and page not in (0, 1, 2, 4):
            raise ValueError("unexpected reader links")
        return links
    if links or page not in (3, 5, 6):
        raise ValueError("unexpected page actions")
    return view["actions"]


def review_instruction(panel):
    if panel.get("subject"):
        return panel["subject"]
    if panel.get("resolution"):
        return "Review pending reply"
    if panel.get("saving"):
        return "Saving defaults…"
    return "Review before saving" if panel.get("defaults") else "Review before sending"


def reader_block(paragraphs, start, end, links=()):
    """Count GTK's child anchors and paragraph breaks without copying them."""
    linked = {link["paragraph"] for link in links}
    at = 0
    for number, paragraph in enumerate(paragraphs):
        text = paragraph["text"]
        if at <= start < end <= at + len(text):
            return text
        at += len(text) + 1 + (number in linked)
    return None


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


def plain_paths(files):
    """Preview local names without opening, resolving, indexing or expanding them."""
    if not 1 <= len(files) <= 32:
        return None
    paths = []
    for file in files:
        path = file.get_path() if file.is_native() else None
        if not path or not os.path.isabs(path) or any(
                unicodedata.category(char) in ("Cc", "Cf", "Cs", "Zl", "Zp") for char in path):
            return None
        paths.append(path)
    text = "\n".join(paths)
    return text if len(text.encode()) <= 65536 else None


def text_points(size):
    # Home measures text in logical display units. CSS pt and Pango
    # points both use 72 per inch at GTK's baseline 96 logical pixels.
    # Keep the desktop's configured DPI and accessibility zoom.
    return size * 72 / 96


INLINE_PADDING = 3


def inline_rise(reader, body):
    # A text anchor places the widget's bottom on the baseline. Move
    # it down by its font's descent and the button's lower padding.
    sample = reader.create_pango_layout("Ag")
    face = reader.get_pango_context().get_font_description().copy()
    face.set_size(round(text_points(body) * Pango.SCALE))
    face.set_weight(Pango.Weight.SEMIBOLD)
    sample.set_font_description(face)
    return sample.get_baseline() - sample.get_size()[1] - INLINE_PADDING * Pango.SCALE


def reader_document(view, links=(), *, reader=None):
    buffer = Gtk.TextBuffer()
    heading, body, title, small, code = view["style"][:5]
    weight = (600, 400, 600, 500, 400)
    sizes = (heading, body, title, small, code)
    # Later tags win in GTK. Every paragraph gap must outrank every
    # base role, including roles first used after a previous gap.
    tags = [buffer.create_tag(None, size_points=text_points(size), weight=weight[role],
                              pixels_below_lines=2, **({"family": "monospace"} if role == 4 else {}))
            for role, size in enumerate(sizes)]
    gaps = {}
    formats = []
    actions = {link["paragraph"]: i for i, link in enumerate(links)}
    if (len(actions) != len(links) or any(not 0 <= i < len(view["reader"]) for i in actions)
            or any(not link["label"] for link in links)):
        raise ValueError("unknown reader link")
    alignment = buffer.create_tag(None, rise=inline_rise(reader, body)) if links else None
    anchors = []
    for number, paragraph in enumerate(view["reader"]):
        role, gap = paragraph["role"], paragraph["gap"]
        if not 0 <= role < len(sizes) or not 0 <= gap <= 32:
            raise ValueError("unknown paragraph")
        if gap not in gaps:
            gaps[gap] = buffer.create_tag(None, pixels_below_lines=gap)
        start = buffer.get_char_count()
        formats.extend((start + a, start + b, style) for a, b, style in reader_runs(paragraph))
        buffer.insert_with_tags(buffer.get_end_iter(), paragraph["text"], tags[role])
        if number in actions:
            offset = buffer.get_char_count()
            anchors.append((actions[number], buffer.create_child_anchor(buffer.get_end_iter())))
            buffer.apply_tag(alignment, buffer.get_iter_at_offset(offset), buffer.get_end_iter())
        last = buffer.get_end_iter()
        last.set_line_offset(0)
        line = last.get_offset()
        buffer.insert_with_tags(buffer.get_end_iter(), "\n", tags[role])
        buffer.apply_tag(gaps[gap], buffer.get_iter_at_offset(line), buffer.get_end_iter())
    if formats:
        styles = reader_styles(buffer, sizes)
        for start, end, style in formats:
            buffer.apply_tag(styles[style], buffer.get_iter_at_offset(start), buffer.get_iter_at_offset(end))
    buffer.place_cursor(buffer.get_start_iter())
    return buffer, anchors


class ReferenceWindow:
    """An in-memory copy of one displayed frame. Only its status stays live."""

    def __init__(self, home, info, previous):
        self.home = home
        self.source = info["source"]
        self.session = info["session"]
        self.window = Gtk.Window(default_width=540, default_height=560)
        self.window.set_transient_for(home.app.window)
        self.window.set_destroy_with_parent(True)
        self.window.connect("close-request", self.closed)
        panel = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        self.window.set_child(panel)
        header = Gtk.Box(spacing=10, margin_top=10, margin_start=12, margin_end=12)
        panel.append(header)
        self.status = Gtk.Label(xalign=0, hexpand=True, wrap=True)
        header.append(self.status)
        self.reader = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, hexpand=True,
                                   left_margin=16, right_margin=16, top_margin=8, bottom_margin=16)
        self.reader.set_editable(False)
        self.reader.update_property([Gtk.AccessibleProperty.LABEL], ["Reference text"])
        buffer, _ = reader_document(previous)
        self.reader.set_buffer(buffer)
        self.find = ReaderFind(self.reader)
        search = Gtk.Button(label="Find")
        search.connect("clicked", lambda _: self.find.open())
        search.set_tooltip_text("Find in this copy (Ctrl+F)")
        header.append(search)
        panel.append(self.find.bar)
        viewport = Gtk.ScrolledWindow(vexpand=True)
        viewport.set_child(self.reader)
        panel.append(viewport)
        keys = Gtk.EventControllerKey()
        keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        keys.connect("key-pressed", self.shortcut)
        self.window.add_controller(keys)
        self.update(info)
        self.window.present()
        self.reader.grab_focus()

    def update(self, info):
        self.window.set_title(info["title"] + " — Reference")
        self.status.set_label("Text as opened   ·   Now " + info["status"])

    def shortcut(self, _, key, code, state):
        mods = state & Gtk.accelerator_get_default_mod_mask()
        if self.find.composing:
            return False
        if self.find.shortcut(key, mods):
            return True
        if mods == Gdk.ModifierType.CONTROL_MASK:
            if key == Gdk.KEY_f:
                self.find.open()
                return True
            if key == Gdk.KEY_w:
                self.window.close()
                return True
        return False

    def clear(self):
        self.reader.set_buffer(Gtk.TextBuffer())
        self.find.close()
        self.home = None

    def closed(self, _):
        if self.home and self.home.reference is self:
            home = self.home
            home.reference = None
            self.clear()
            home.enqueue({"op": "unpin", "source": self.source})
        return False


class ChoiceList(Gtk.Box):
    """Filter local labels without renumbering Home's choices or editing the session search."""

    @staticmethod
    def fold(text):
        return "".join(c for c in unicodedata.normalize("NFD", text.casefold())
                       if not unicodedata.combining(c))

    def __init__(self, popover, heading, choices, pick):
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.field = Gtk.SearchEntry()
        self.field.set_property("placeholder-text", "Filter choices")
        self.field.update_property([Gtk.AccessibleProperty.LABEL], [heading])
        self.append(self.field)
        area = Gtk.ScrolledWindow()
        area.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        self.scroller = area
        area.set_min_content_width(304)
        area.set_max_content_height(186)
        area.set_propagate_natural_height(True)
        self.append(area)
        self.list = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
        self.list.update_property([Gtk.AccessibleProperty.LABEL], [heading])
        area.set_child(self.list)
        self.empty = Gtk.Label(label="No matches. Try another word.", xalign=0)
        self.append(self.empty)
        self.entries = []
        self.pick = pick
        self.current = 0
        self.expired = False
        for index, (title, group, selected) in enumerate(choices):
            if selected:
                self.current = index
            label = ("✓  " if selected else "") + title
            if group:
                label += "  ·  " + group
            line = Gtk.Label(label=label, xalign=0)
            line.set_wrap(True)
            line.set_wrap_mode(Pango.WrapMode.WORD_CHAR)
            line.set_max_width_chars(34)
            line.set_margin_start(7)
            line.set_margin_end(7)
            line.set_margin_top(6)
            line.set_margin_bottom(6)
            row = Gtk.ListBoxRow()
            row.set_child(line)
            self.list.append(row)
            self.entries.append((row, self.fold(label)))
        self.field.connect("changed", self.filter)
        self.field.connect("stop-search", lambda *_: popover.popdown())
        self.field.connect("activate", lambda *_: self.choose(self.list, self.list.get_selected_row()))
        self.list.connect("row-activated", self.choose)
        keys = Gtk.EventControllerKey()
        keys.connect("key-pressed", self.navigate)
        self.field.add_controller(keys)
        self.field.connect("map", lambda field: field.grab_focus())
        self.filter(self.field)
        popover.set_child(self)

    def navigate(self, _, key, code, state):
        if state & Gtk.accelerator_get_default_mod_mask() or key not in (Gdk.KEY_Down, Gdk.KEY_Up):
            return False
        selected = self.list.get_selected_row()
        if selected is not None:
            offset = 1 if key == Gdk.KEY_Down else -1
            index = selected.get_index() + offset
            while 0 <= index < len(self.entries):
                row = self.entries[index][0]
                if row.get_visible():
                    self.list.select_row(row)
                    self.reveal()
                    break
                index += offset
        return True

    def reveal(self, *_):
        row = self.list.get_selected_row()
        if row is not None and self.list.get_mapped():
            rect = row.get_allocation()
            if rect.height == 0:
                return True
            self.scroller.get_vadjustment().clamp_page(rect.y, rect.y + rect.height)
        return False

    def expire(self):
        # Keep the field as the target of unfinished typing until the user
        # dismisses the popover. No item from the old frame can be chosen.
        self.expired = True
        self.pick = None
        self.list.unselect_all()
        self.scroller.set_visible(False)
        self.empty.set_text("Choices changed. Press Esc and reopen.")
        self.empty.set_visible(True)
        self.field.update_property([Gtk.AccessibleProperty.LABEL], [self.empty.get_text()])

    def filter(self, field):
        if self.expired:
            return
        words = self.fold(field.get_text()).split()
        first = None
        for index, (row, text) in enumerate(self.entries):
            matches = all(word in text for word in words)
            row.set_visible(matches)
            if matches and (first is None or (not words and index == self.current)):
                first = row
        self.empty.set_visible(first is None)
        if first is None:
            self.list.unselect_all()
        else:
            self.list.select_row(first)
            self.list.add_tick_callback(self.reveal)

    def choose(self, _, row):
        if (self.pick is not None and self.get_mapped() and row is not None
                and row.get_visible() and row.get_parent() == self.list):
            pick, self.pick = self.pick, None
            pick(row.get_index())


class Overview:
    """One inherited Home connection. GTK owns preedit, scrolling and native text selection."""

    MARKS = {"Needs you": "?", "Working": "▶", "Idle": "Ⅱ", "Landing": "↑", "Done": "✓", "Closed": "×"}

    def __init__(self, app):
        self.app = app
        self.channel = HomeChannel(self.receive, self.disconnect)
        self.reference = None
        self.packet = self.view = self.waiting = None
        self.next = 0
        self.queue = []
        self.rows = []
        self.row_widgets = []
        self.list_query = ""
        self.list_filter = 0
        self.unfiltered_position = None
        self.previous = ""
        self.marked = self.find_marked = False
        self.refreshing = self.refused = False
        self.width = 0
        self.zoom = 100
        self.compact = True
        self.narrow_reader = False
        self.collapsed = False
        self.last_split = self.split_position = 0
        self.preferred_split = None
        self.receipt = self.visible = self.last_style = None
        self.commit_source = self.report_source = None
        self.root = None
        self.reader_key = self.reader_id = None
        self.reader_version = 0
        self.visit_bar = self.visit_source = self.reader_visit = None
        self.reader_offsets = {}
        self.review_key = self.exposure = self.pressed = None
        self.picker = None
        self.popovers = ()
        self.menu_release = None
        self.document = None
        self.path_panel = None
        self.timer = None

    def connect(self):
        self.app.window.connect("notify::is-active", self.visibility)
        self.app.window.connect("map", self.visibility)
        self.app.window.connect("unmap", self.visibility)
        self.timer = GLib.timeout_add(175, self.resized)

    def close(self):
        for tag in (self.timer, self.report_source, self.commit_source, self.menu_release):
            if tag is not None:
                GLib.source_remove(tag)
        self.menu_release = None
        self.close_reference()
        self.channel.close()

    def close_reference(self):
        if self.reference:
            old, self.reference = self.reference, None
            old.clear()
            old.window.destroy()

    def visit_key(self):
        visits = (self.view or {}).get("visits")
        if not visits or not visits["current"]:
            return None
        return (self.packet["epoch"], visits["current"], visits.get("back"), visits.get("forward"))

    def can_travel(self, forward):
        key = self.visit_key()
        return (key and key[2 + int(forward)] and key[2 + int(forward)] != key[1]
                and self.view["connected"] and self.view["draft"]["editable"]
                and not self.view.get("review") and not self.replying() and not self.unsaved()
                and not self.waiting and not self.queue and not self.reader_find.composing
                and not self.find_marked)

    def travel(self, forward):
        if not self.can_travel(forward):
            return False
        self.open_reader({"op": "travel", "frame": self.packet["frame"], "forward": forward})
        return True

    def visit_clicked(self, _, source, forward):
        # A held button cannot follow a new route in the same position.
        if source == self.visit_key() and not self.covered():
            self.travel(forward)

    def sync_visits(self):
        if self.visit_bar is None:
            return
        source = self.visit_key()
        self.visit_bar.set_visible(source is not None)
        if source is None:
            return
        if self.visit_source != source:
            self.visit_source = source
            while (old := self.visit_bar.get_first_child()) is not None:
                self.visit_bar.remove(old)
            for forward, icon, label, key in ((False, "previous", "Back", "Left"),
                                              (True, "next", "Forward", "Right")):
                button = Gtk.Button(icon_name=f"go-{icon}-symbolic")
                button.update_property([Gtk.AccessibleProperty.LABEL], [label])
                button.set_tooltip_text(f"{label} (Alt+{key})")
                button.set_focus_on_click(False)
                button.connect("clicked", self.visit_clicked, source, forward)
                self.visit_bar.append(button)
        self.visit_bar.get_first_child().set_sensitive(bool(self.can_travel(False)))
        self.visit_bar.get_last_child().set_sensitive(bool(self.can_travel(True)))

    def can_pin_reader(self):
        return bool(self.view and self.view.get("pinnable") and self.reader.get_mapped())

    def pin(self):
        if (self.can_pin_reader() and not self.marked and not self.refused
                and not self.switching() and not self.waiting and not self.queue):
            self.enqueue({"op": "pin", "frame": self.packet["frame"]})

    def update_reference(self, before, packet):
        info = (packet.get("overview") or {}).get("reference")
        if not before or packet["epoch"] != before["epoch"] or not info:
            self.close_reference()
            return
        if self.reference and (self.reference.source, self.reference.session) == (info["source"], info["session"]):
            self.reference.update(info)
            return
        self.close_reference()
        previous = before.get("overview")
        if (previous and previous.get("pinnable") and info["source"] == before["frame"]
                and info["session"] == previous.get("selected")):
            if self.reader.get_mapped():
                self.reference = ReferenceWindow(self, info, previous)
            else:
                self.enqueue({"op": "unpin", "source": info["source"]})

    def reset_reader(self):
        self.reader_key = self.reader_id = self.reader_visit = self.visit_source = None
        self.reader_offsets.clear()
        if self.visit_bar is not None:
            self.visit_bar.set_visible(False)
        if self.root:
            self.reader_find.close()

    def disconnect(self):
        self.close_reference()
        interrupted = self.unsaved()
        self.packet = self.view = self.waiting = None
        self.queue.clear()
        self.reset_reader()
        self.app.overview.set_visible(False)
        if interrupted and self.root:
            self.keep_draft()
            return
        self.app.stack.set_visible_child(self.app.terminal)
        self.app.terminal.grab_focus()

    def visibility(self, *_, force=False):
        window = self.app.window
        mapped = window.get_mapped()
        active = mapped and window.is_active()
        # A mapped popover can briefly take keyboard focus on X11. Keep
        # the current surface, with no credit for anything behind the
        # menu. Never activate a window on the strength of a popup.
        if (not force and mapped and not active and self.visible and self.view
                and (self.menu_release is not None or any(menu.get_visible() for menu in self.popovers))):
            return
        if self.packet is not None and (force or self.visible != active):
            self.visible = active
            self.receipt = self.exposure = None
            if not active and self.review_key:
                self.review.set_sensitive(False)
            self.enqueue({"op": "visible", "active": active})
            self.schedule_report()

    def menu_visibility(self, menu, *_):
        if self.menu_release is not None:
            GLib.source_remove(self.menu_release)
            self.menu_release = None
        if menu.get_visible():
            # Revoke the old area even if the menu closes before the
            # next idle report. An earlier mouse press cannot follow it.
            if self.pressed is not None:
                self.pressed = (object(), None)
            if self.visible and self.view and self.review_key:
                self.review.set_sensitive(False)
                frame = self.packet["frame"]
                self.exposure = (frame, None)
                self.write(0, {"op": "exposed", "frame": frame, "key": self.review_key, "area": None})
        elif self.visible and self.view and not self.app.closing:
            # Popdown can notify before X11 has released its keyboard
            # grab. Stay covered until the resulting focus events arrive.
            self.menu_release = GLib.idle_add(self.sync_menu)
        self.schedule_report()

    def sync_menu(self):
        # GTK has finished hiding the popover. Process its queued display
        # requests, then let GDK deliver focus changes before the next idle.
        self.app.window.get_display().sync()
        self.menu_release = GLib.idle_add(self.finish_menu)
        return False

    def finish_menu(self):
        self.menu_release = None
        self.visibility()
        self.schedule_report()
        return False

    def window_size(self):
        # The pipe can open before the first allocation. Use GTK's requested
        # size to avoid flashing a narrow layout and invalidating that frame.
        window = self.app.window
        width, height = window.get_default_size()
        return max(1, window.get_width() or width), max(1, window.get_height() or height)

    def metrics(self, op="resize"):
        self.width, _ = self.window_size()
        self.enqueue({"op": op, "width": self.width, "zoom": self.zoom, "compact": self.compact})

    def resized(self):
        window = self.app.window
        if self.app.closing:
            return False
        if self.view is not None and window.get_mapped():
            if window.get_width() and self.width != window.get_width():
                self.metrics()
            elif self.last_split:
                # A squeeze and return between ticks needs no new Home frame.
                self.layout_split(self.last_split)
            self.fit_prompt()
        return True

    # A reader link can start a review and replace the editor.
    SWITCH = ("compose", "review", "follow", "terminal", "choose", "preview", "cancel")

    @staticmethod
    def destination_key(view):
        if not view:
            return None
        draft = view["draft"]
        if draft.get("answer") is not None:
            return ("answer", draft["answer"])
        return draft.get("reply")

    def enqueue(self, intent):
        if self.packet is None:
            return
        if self.queue and intent["op"] in ("search", "resize") and self.queue[-1]["op"] == intent["op"]:
            self.queue.pop()
        if len(self.queue) >= 32:
            self.refuse()
            return
        self.queue.append(intent)
        # The editor must stop accepting text as soon as a document can
        # change, including while another request is awaiting its reply.
        if intent["op"] in self.SWITCH and self.root:
            self.editor.set_editable(False)
        self.advance()
        self.sync_visits()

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
            intent.setdefault("frame", self.packet["frame"])
        self.next += 1
        self.waiting = intent
        self.write(self.next, intent)

    def write(self, number, intent):
        self.channel.send({"v": 1, "id": number, "epoch": self.packet["epoch"], "intent": intent})

    def replying(self):
        return self.view is not None and self.view["draft"].get("reply") is not None

    def switching(self):
        return any(i and i["op"] in self.SWITCH for i in [self.waiting, *self.queue])

    def editing(self):
        choices = [self.waiting, *self.queue]
        return any(i and i["op"] in ("replace", "undo") for i in choices)

    def unsaved(self):
        return self.refused or self.editing() or self.marked or self.commit_source is not None

    def keep_draft(self):
        self.refused = True
        self.sync_visits()
        self.info.set_text("Unsaved. Copy the draft before restoring.")
        self.find.set_sensitive(False)
        self.filter.set_sensitive(False)
        self.resume.set_sensitive(False)
        self.go.set_sensitive(False)
        self.destination.set_sensitive(False)
        for button in (self.respond, self.item_picker, self.missions, self.steer, self.resolve, self.new_prompt):
            button.set_sensitive(False)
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
        before = self.destination_key(self.view)
        after = self.destination_key(packet["overview"])
        if before != after and self.unsaved():
            self.refused = True
            self.waiting = None
            self.queue.clear()
        prior_packet = self.packet
        self.packet = packet
        if self.waiting is not None and packet["ack"] == self.next:
            if packet["error"] and self.waiting["op"] in ("replace", "undo"):
                self.refused = True
                self.queue.clear()
            self.waiting = None
        previous = self.view
        self.view = packet["overview"]
        if fresh or self.view is None:
            self.reset_reader()
        self.app.overview.set_visible(self.view is None)
        if self.view is not None:
            if self.root is None:
                self.build()
            self.refresh(restore_selection=fresh or previous is None)
            if previous is None:
                self.app.stack.set_visible_child(self.root)
                (self.editor if self.editor.get_editable() else self.reader if self.replying() else self.find).grab_focus()
            elif before != after and not self.picker:
                if self.editor.get_editable():
                    self.editor.grab_focus()
                elif self.review_key:
                    self.reader.grab_focus()
        elif self.unsaved() and self.root:
            self.waiting = None
            self.queue.clear()
            self.keep_draft()
        elif previous is not None:
            self.app.stack.set_visible_child(self.app.terminal)
            self.app.terminal.grab_focus()
            self.visibility(force=True)
        self.update_reference(prior_packet, packet)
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

        bar.add_css_class("home-controls")
        self.collapse = button(bar, "Hide list", self.toggle_sidebar, "Hide sidebar (Ctrl Shift S)")
        self.collapse.update_property([Gtk.AccessibleProperty.LABEL], ["Hide sidebar"])
        self.find = Gtk.SearchEntry()
        self.find.set_property("placeholder-text", "Find sessions")
        self.find.set_hexpand(True)
        delegate = self.find.get_delegate()
        if isinstance(delegate, Gtk.Text):
            delegate.connect("preedit-changed", self.search_preedit)
        self.find.connect("changed", self.search)
        self.find.connect("activate", self.first_result)
        self.find.connect("next-match", self.first_result)
        self.find.update_property([Gtk.AccessibleProperty.LABEL], ["Find sessions"])
        self.find.set_tooltip_text("Return opens the first result")
        bar.append(self.find)
        self.filter = Gtk.MenuButton(label="Filter")
        sections = Gtk.Popover()
        sections.connect("show", self.show_filters)
        self.filter.set_popover(sections)
        bar.append(self.filter)
        self.back = button(bar, "Sessions", self.sessions)
        self.home = button(bar, "Summary", self.summary)
        self.topbar = bar
        self.page_bar = Gtk.Box()
        self.page_bar.add_css_class("linked")
        self.page_bar.update_property([Gtk.AccessibleProperty.LABEL], ["Pages"])
        self.page_buttons = {}
        self.direct_pages = None
        self.page_strip = Gtk.ScrolledWindow()
        self.page_strip.set_policy(Gtk.PolicyType.EXTERNAL, Gtk.PolicyType.NEVER)
        self.page_strip.set_propagate_natural_width(True)
        self.page_strip.set_child(self.page_bar)
        bar.append(self.page_strip)
        self.item_picker = Gtk.MenuButton(label="Workers")
        items = Gtk.Popover()
        items.connect("show", self.show_items)
        self.item_picker.set_popover(items)
        bar.append(self.item_picker)
        self.missions = button(bar, "Missions", lambda: self.browse(None, self.packet["frame"], 4),
                               "Back to Missions")
        self.respond = button(bar, "Reply…", lambda: self.change_document(True), "Reply to this session")
        self.smaller = button(bar, "A−", lambda: self.scale(-10), "Decrease text size")
        self.larger = button(bar, "A+", lambda: self.scale(10), "Increase text size")
        self.spacing = button(bar, "Roomier", self.density, "Change row spacing")
        self.resume = button(bar, "Terminal", self.show_terminal)
        # A click must not take focus away from the draft before we read its selection.
        self.resume.set_focus_on_click(False)
        self.delivery = Gtk.Box(spacing=6, visible=False)
        self.root.append(self.delivery)
        self.delivery_message = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, hexpand=True)
        self.delivery.append(self.delivery_message)
        self.result = Gtk.Label(xalign=0, ellipsize=Pango.EllipsizeMode.END)
        self.result.add_css_class("session-title")
        self.result.add_css_class("attention")
        self.advice = Gtk.Label(xalign=0, ellipsize=Pango.EllipsizeMode.END)
        self.advice.add_css_class("session-meta")
        self.delivery_message.append(self.result)
        self.delivery_message.append(self.advice)
        self.last_delivery = None
        self.delivery_target = None
        self.show_start = self.dismiss_result = None
        self.build_panes()
        self.root.append(self.panes)
        self.list = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
        self.list.update_property([Gtk.AccessibleProperty.LABEL], ["Sessions"])
        self.list.add_css_class("navigation-sidebar")
        empty = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin_top=16, halign=Gtk.Align.CENTER)
        self.empty_list = Gtk.Label()
        empty.append(self.empty_list)
        self.clear_button = button(empty, "Clear search", self.clear_results)
        self.list.set_placeholder(empty)
        self.list.connect("row-activated", self.read_row)
        self.list.connect("row-selected", self.read_row)

        def scroll(child, parent):
            box = Gtk.ScrolledWindow()
            box.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            box.set_child(child)
            if parent is not None:
                parent.append(box)
            return box

        self.sidebar = scroll(self.list, None)
        self.panes.set_start_child(self.sidebar)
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
        self.reader_buttons = []
        self.reader.set_editable(False)
        actions = Gio.SimpleActionGroup()
        self.copy_block = Gio.SimpleAction.new("block", GLib.VariantType.new("t"))
        self.copy_block.connect("activate", lambda _, version: self.copy_selected_block(version.unpack()))
        actions.add_action(self.copy_block)
        self.reader.insert_action_group("reader", actions)
        self.reader.update_property([Gtk.AccessibleProperty.DESCRIPTION],
                                    ["Select part of a block and press Ctrl Alt C to copy the entire block."])
        self.reading = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6, hexpand=True)
        self.panes.set_end_child(self.reading)
        self.balances = Gtk.Box(spacing=12, homogeneous=True, margin_start=10, margin_end=10)
        self.readings = []
        self.reading.append(self.balances)
        self.reader_find = ReaderFind(self.reader, self.sync_visits)
        self.reading.append(self.reader_find.bar)
        self.transcript = scroll(self.reader, self.reading)
        self.transcript.set_vexpand(True)
        self.transcript.get_vadjustment().connect("value-changed", self.schedule_report)
        self.transcript.get_vadjustment().connect("changed", self.schedule_report)
        self.editor = text_view("New session prompt")
        self.editor.add_css_class("composer")
        self.editor.connect("preedit-changed", self.preedit)
        if hasattr(Gdk, "FileList"):
            drop = Gtk.DropTarget.new(Gdk.FileList, Gdk.DragAction.COPY)
            drop.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
            drop.connect("drop", self.drop_paths)
            self.editor.add_controller(drop)
            self.editor.connect("paste-clipboard", self.paste_paths)
        buffer = self.editor.get_buffer()
        if hasattr(buffer, "set_enable_undo"):
            buffer.set_enable_undo(False)
        buffer.connect("changed", self.changed)
        self.compose = Gtk.Overlay()
        self.compose.add_css_class("draft")
        self.compose.set_child(scroll(self.editor, None))
        self.hint = Gtk.Label(halign=Gtk.Align.START, valign=Gtk.Align.START)
        self.hint.add_css_class("dim-label")
        self.hint.add_css_class("composer")
        self.hint.set_margin_start(12)
        self.hint.set_margin_top(8)
        self.hint.set_can_target(False)
        self.hint.set_ellipsize(Pango.EllipsizeMode.END)
        self.compose.add_overlay(self.hint)
        self.root.append(self.compose)
        self.fit_key = None
        self.answers = Gtk.MenuButton(label="Choose an answer")
        answers = Gtk.Popover()
        answers.connect("show", self.show_answers)
        self.answers.set_popover(answers)
        self.root.append(self.answers)
        self.edit_answer = button(self.root, "Edit answer…", self.reopen_answer, "Edit your written answer")
        self.copy_link = self.address_target = None
        foot = self.footer = Gtk.Box(spacing=6)
        self.root.append(foot)
        self.go = Gtk.MenuButton(label="Go to")
        foot.append(self.go)
        choices = Gtk.Popover()
        self.go.set_popover(choices)
        choices.connect("show", self.show_sections)
        self.new_prompt = button(foot, "New prompt", lambda: self.change_document(False))
        self.resolve = button(foot, "Withdraw…", lambda: self.check_reply(True))
        self.steer = button(foot, "Steer…", lambda: self.review_reply(True), "Review a change to the current turn")
        self.cancel = button(foot, "Cancel", self.cancel_review)
        self.unread = button(foot, "Show unread text", self.show_unread, "Return to the first unread part")
        self.destination = Gtk.MenuButton(label="Model…")
        self.destination.set_tooltip_text("Choose a model, effort, login, or folder")
        self.destinations = Gtk.Popover()
        self.destinations.connect("show", self.show_destinations)
        self.destination.set_popover(self.destinations)
        self.popovers = (answers, choices, self.destinations, items, sections)
        for popover in self.popovers:
            popover.connect("notify::visible", self.menu_visibility)
            popover.connect("closed", self.choices_closed)
        foot.append(self.destination)
        self.info = Gtk.Label(hexpand=True, xalign=0, ellipsize=Pango.EllipsizeMode.MIDDLE)
        foot.append(self.info)
        self.review = button(foot, "Review in terminal", self.review_or_restore)
        click = Gtk.GestureClick.new()
        click.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        click.connect("pressed", self.start_press)
        click.connect("released", self.end_press)
        self.review.add_controller(click)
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

    def search_preedit(self, _, marked):
        self.find_marked = bool(marked)
        self.sync_choice_buttons()

    def search(self, field):
        if self.refreshing or not self.view or self.replying() or self.review_key:
            return
        # A clear can arrive before the first search is acknowledged.
        latest = next((i["query"] for i in [*reversed(self.queue), self.waiting]
                       if i and i["op"] == "search"), self.view["query"])
        if field.get_text() != latest:
            self.enqueue({"op": "search", "query": field.get_text()})

    def current_results(self):
        pending = any(i and i["op"] in ("search", "filter") for i in [self.waiting, *self.queue])
        return (self.view is not None and not self.switching() and not self.refused and not self.marked
                and not self.replying() and not self.review_key and not pending and not self.find_marked
                and self.find.get_text() == self.view["query"])

    def first_result(self, *_):
        # Home can acknowledge a query before the history reply changes its first match.
        if not self.current_results() or self.view.get("waiting") or not self.rows:
            return
        self.read_row(None, self.row_widgets[0][0])
        if self.reading.get_visible():
            self.reader.grab_focus()

    def clear_results(self):
        if not self.current_results() or self.rows:
            return
        if self.list_filter:
            self.pick_filter(None, self.packet["epoch"], self.packet["frame"], 0)
        elif self.view["query"]:
            self.find.set_text("")

    def show_filters(self, popover):
        options = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=3)
        popover.set_child(options)
        if not self.current_results():
            self.filter.popdown()
            return
        for entry in self.view.get("filters", []):
            here = self.view["filter"] == entry["index"]
            label = f'{entry["label"]} ({entry["count"]})'
            option = Gtk.Button(label=("✓ " if here else "") + label)
            option.connect("clicked", self.pick_filter, self.packet["epoch"], self.packet["frame"], entry["index"])
            options.append(option)

    def pick_filter(self, _button, epoch, frame, section):
        self.filter.popdown()
        if (not self.current_results() or self.packet["epoch"] != epoch or self.packet["frame"] != frame
                or not any(f["index"] == section for f in self.view.get("filters", []))):
            self.info.set_text("Reopen the filter to see the latest counts.")
            return
        self.enqueue({"op": "filter", "section": section, "frame": frame})

    def toggle_sidebar(self):
        if (not self.view or not self.view["style"][6] or self.marked
                or self.review_key or self.replying()):
            return
        if self.collapsed:
            self.sessions()
            return
        self.collapsed = True
        self.narrow_reader = True
        self.flow()
        self.reader.grab_focus()

    def sessions(self):
        self.collapsed = False
        self.narrow_reader = False
        self.flow()
        self.find.grab_focus()

    def read_row(self, _box, row):
        if self.refreshing or row is None or not self.current_results() or not 0 <= row.get_index() < len(self.rows):
            return
        selected = self.rows[row.get_index()]["id"]
        self.narrow_reader = True
        if self.showing_session() and self.view["selected"] == selected:
            self.flow()
            return
        if self.waiting and self.waiting.get("session") == selected:
            return
        self.enqueue({"op": "read", "frame": self.packet["frame"], "session": selected})

    def fit_prompt(self):
        if not self.view or not self.compose.get_visible():
            return
        buffer = self.editor.get_buffer()
        count = buffer.get_char_count()
        self.hint.set_visible(not count and not self.marked and self.editor.get_editable())
        _, height = self.window_size()
        low, high = self.view.get("composer", (54, 162))
        key = (self.editor.get_width(), height, low, high, self.view["style"][1])
        if key == self.fit_key or self.marked:
            return
        self.fit_key = key
        cap = min(high, int(height * (0.23 if height < 430 else 0.32)))
        if count >= 8192:
            needed = cap
        elif count and self.editor.get_mapped():
            end = self.editor.get_iter_location(buffer.get_end_iter())
            needed = end.y + end.height + self.editor.get_top_margin() + self.editor.get_bottom_margin() + 2
        else:
            needed = low
        self.compose.set_size_request(-1, max(1, min(cap, max(low, needed))))

    def sync_choice_buttons(self):
        self.sync_visits()
        if self.view:
            self.page_strip.set_sensitive(self.current_results() and self.view["connected"])
            enabled = self.view["draft"]["editable"] and self.view["connected"]
            self.destination.set_sensitive(self.choosing(self.destination) or (enabled and not self.unsaved()))

    def preedit(self, _, marked):
        self.marked = bool(marked)
        self.fit_key = None
        self.hint.set_visible(False)
        if not self.marked:
            self.changed()
        self.sync_choice_buttons()

    def changed(self, *_):
        self.fit_key = None
        self.hint.set_visible(False)
        if not self.refreshing and not self.marked and self.commit_source is None:
            self.commit_source = GLib.idle_add(self.commit)
            self.sync_visits()

    def commit(self):
        self.commit_source = None
        if self.refused or self.marked or not self.view or not self.view["draft"]["editable"]:
            return False
        text = text_of(self.editor.get_buffer())
        if self.previous == text:
            # Cancelling composition sends no edit and gets no Home reply.
            self.sync_choice_buttons()
            self.fit_prompt()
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

    def change_document(self, replying):
        if self.marked or self.refused or not self.view or self.view.get("review"):
            return
        self.finish_edit()
        buttons = self.view.get("conversation", {})
        buffer = self.editor.get_buffer()
        text = text_of(buffer)
        if (self.waiting or self.queue or self.unsaved() or text != self.view["draft"]["text"]
                or not buttons.get("enter" if replying else "back")):
            return

        def offset(mark):
            return len(text[:buffer.get_iter_at_mark(mark).get_offset()].encode())

        self.enqueue({"op": "compose", "frame": self.packet["frame"], "revision": self.packet["revision"],
                      "replying": replying, "anchor": offset(buffer.get_selection_bound()),
                      "caret": offset(buffer.get_insert())})

    def can_check_reply(self):
        if (not self.view or not self.view["connected"] or not self.replying() or self.view["draft"]["editable"]
                or self.view.get("review") or self.unsaved() or self.waiting or self.queue):
            return False
        buttons = self.view["conversation"]
        pending = buttons.get("pending")
        return (pending and pending["check"] and not buttons["steer"] and not buttons["queue"]
                and not buttons["send"])

    def check_reply(self, change):
        if (not self.can_check_reply() or self.covered() or self.reader_find.composing
                or text_of(self.editor.get_buffer()) != self.view["draft"]["text"]):
            return
        if not change:
            self.enqueue({"op": "check_reply", "frame": self.packet["frame"]})
        elif self.view["conversation"]["pending"].get("change") in ("withdraw", "new"):
            self.enqueue({"op": "review", "kind": "resolve", "frame": self.packet["frame"],
                          "revision": self.packet["revision"]})

    def review_reply(self, steer):
        if not self.replying() or self.marked or self.refused or self.switching() or self.view.get("review"):
            return
        self.finish_edit()
        buttons = self.view["conversation"]
        offered = buttons["steer"] if steer else (buttons["queue"] or buttons["send"])
        if offered and not self.unsaved() and text_of(self.editor.get_buffer()) == self.view["draft"]["text"]:
            self.enqueue({"op": "review", "kind": "steer" if steer else "reply",
                          "frame": self.packet["frame"], "revision": self.packet["revision"]})

    def insertion(self):
        if (not self.view or self.replying() or self.switching() or self.unsaved()
                or not self.editor.get_editable() or self.view.get("review")):
            return None
        buffer = self.editor.get_buffer()
        if text_of(buffer) != self.view["draft"]["text"]:
            return None
        return (self.packet["epoch"], self.packet["revision"],
                buffer.get_iter_at_mark(buffer.get_selection_bound()).get_offset(),
                buffer.get_iter_at_mark(buffer.get_insert()).get_offset())

    def drop_paths(self, _, value, x, y):
        at = self.insertion()
        if at:
            self.offer_paths(value.get_files(), at)
        return True

    def paste_paths(self, editor):
        clipboard = editor.get_clipboard()
        if not clipboard.get_formats().contain_gtype(Gdk.FileList):
            return
        editor.stop_emission_by_name("paste-clipboard")
        at = self.insertion()
        if not at:
            return

        def ready(source, result):
            try:
                files = source.read_value_finish(result)
                if files and at == self.insertion():
                    self.offer_paths(files.get_files(), at)
            except GLib.Error:
                self.info.set_text("The clipboard changed. Try again.")

        clipboard.read_value_async(Gdk.FileList, GLib.PRIORITY_DEFAULT, None, ready)

    def pick_paths(self, _, folder):
        self.go.popdown()
        at = self.insertion()
        if not at or self.path_panel:
            return
        panel = Gtk.FileChooserNative.new(
            "Choose folders" if folder else "Choose files", self.app.window,
            Gtk.FileChooserAction.SELECT_FOLDER if folder else Gtk.FileChooserAction.OPEN,
            "Review Paths", "Cancel")
        self.path_panel = panel
        panel.set_modal(True)
        panel.set_select_multiple(True)

        def response(chooser, result):
            files = list(chooser.get_files()) if result == Gtk.ResponseType.ACCEPT else []
            chooser.destroy()
            self.path_panel = None
            if files:
                self.offer_paths(files, at)

        panel.connect("response", response)
        panel.show()

    def offer_paths(self, files, at):
        if self.path_panel or at != self.insertion():
            return
        text = plain_paths(files)
        if text is None:
            self.info.set_text("Choose up to 32 local paths. Each must fit on one line.")
            return
        dialog = Gtk.Dialog(title="Insert paths?", transient_for=self.app.window, modal=True)
        dialog.add_button("Cancel", Gtk.ResponseType.CANCEL)
        dialog.add_button("Insert", Gtk.ResponseType.ACCEPT)
        dialog.set_default_response(Gtk.ResponseType.CANCEL)
        body = dialog.get_content_area()
        body.set_spacing(10)
        body.append(Gtk.Label(label="Add these paths as plain text to the draft. The files stay on disk.", wrap=True))
        sample = Gtk.TextView(editable=False, monospace=True, wrap_mode=Gtk.WrapMode.WORD_CHAR)
        sample.get_buffer().set_text(text)
        scroll = Gtk.ScrolledWindow(min_content_width=360, min_content_height=128)
        scroll.set_child(sample)
        body.append(scroll)
        self.path_panel = dialog

        def response(panel, result):
            self.path_panel = None
            panel.destroy()
            if result != Gtk.ResponseType.ACCEPT:
                return
            if self.insertion() != at:
                self.info.set_text("The draft changed. Choose the paths again.")
                return
            # Send the edit only once the parent owns focus again.
            def insert(*_):
                if not self.app.window.is_active() or not self.view:
                    return
                if self.insertion() == at:
                    self.visibility(force=True)
                    self.editor.grab_focus()
                    buffer = self.editor.get_buffer()
                    buffer.delete_selection(True, True)
                    buffer.insert_at_cursor(text)
            if self.app.window.is_active():
                insert()
            else:
                def restored(window, _):
                    if window.is_active():
                        window.disconnect(handler)
                        insert()
                handler = self.app.window.connect("notify::is-active", restored)

        dialog.connect("response", response)
        dialog.present()

    def review_or_restore(self):
        if self.pressed is not None:
            _, target = self.pressed
            self.pressed = None
            if target is None or self.review_target() != target:
                return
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
        elif self.view and (panel := self.view.get("review")):
            if panel.get("writing"):
                self.preview_answer()
                return
            frame = self.packet["frame"]
            area = self.review_area()
            if (not self.waiting and not self.queue and panel["ready"] and area
                    and self.exposure == (frame, area) and panel["through"] == area["height"]):
                self.review.set_sensitive(False)
                self.enqueue({"op": "confirm", "frame": frame, "key": panel["key"]})
        elif self.replying():
            if self.view["conversation"].get("pending"):
                self.check_reply(False)
            else:
                self.review_reply(False)
        elif self.view:
            action = self.view.get("controls", {}).get("action", 2)
            if action in (1, 2):
                self.navigate("prompt")
            elif action in (3, 4):
                self.navigate("requests")

    def navigate(self, route):
        if not self.view or self.marked or self.refused or self.switching() or self.view.get("review") or self.replying():
            return
        self.finish_edit()
        if self.view.get("question") and self.view.get("permission"):
            return
        request = "permission" if self.view.get("permission") else "question"
        offered = {"prompt": "launch", "requests": request}.get(route)
        if offered and self.view.get(offered) and not self.editing():
            if text_of(self.editor.get_buffer()) == self.view["draft"]["text"]:
                self.enqueue({"op": "review", "kind": "prompt" if route == "prompt" else request,
                              "frame": self.packet["frame"], "revision": self.packet["revision"]})
            return
        self.terminal(route)

    def choice_source(self):
        # A covered review changes frame as it loses its visibility
        # receipt. Only the same question and answers can survive that.
        panel = self.view.get("review")
        if self.picker == self.answers.get_popover() and panel:
            return (self.packet["epoch"], panel["key"], panel["options"], panel.get("selected"),
                    panel.get("writing"), panel.get("written"))
        return self.packet["epoch"], self.packet["frame"]

    def show_choices(self, popover, heading, choices, pick):
        self.picker = popover
        self.choice_version = self.choice_source()
        ChoiceList(popover, heading, choices, pick)

    def choices_closed(self, popover):
        if self.picker == popover:
            self.picker = None
            if self.view and popover.get_child().expired:
                self.refresh()

    def choosing(self, button):
        return self.picker == button.get_popover()

    def show_destinations(self, popover):
        if not self.view or self.unsaved():
            return
        epoch, frame = self.packet["epoch"], self.packet["frame"]
        choices = [(o["label"], o["group"], o["selected"]) for o in self.view.get("destinations", [])]
        count = len(choices)
        choices.append(("All choices in terminal", "", False))

        def pick(index):
            popover.popdown()
            if (not self.view or self.unsaved() or self.packet["epoch"] != epoch
                    or self.packet["frame"] != frame or self.switching()):
                self.info.set_text("Reopen the menu to see the latest choices.")
                return
            if index == count:
                self.terminal("prompt")
                return
            self.enqueue({"op": "pick", "frame": frame, "revision": self.packet["revision"], "index": index})
            self.editor.grab_focus()

        self.show_choices(popover, "Prompt settings", choices, pick)

    def cancel_review(self):
        if self.view and not self.marked and not self.switching() and (panel := self.view.get("review")):
            if panel.get("saving"):
                return
            self.finish_edit()
            self.enqueue({"op": "cancel", "key": panel["key"]})

    def resizing(self):
        return any(i and i["op"] == "resize" for i in [self.waiting, *self.queue])

    def preview_answer(self):
        if not self.view or self.unsaved() or self.switching() or self.resizing() or self.covered():
            return
        panel = self.view.get("review")
        text = text_of(self.editor.get_buffer())
        if (panel and panel.get("writing") and self.view["draft"].get("answer") == panel["key"]
                and text.strip() and text == self.view["draft"]["text"]):
            self.review.set_sensitive(False)
            self.enqueue({"op": "preview", "key": panel["key"], "frame": self.packet["frame"]})

    def reopen_answer(self):
        if not self.view or self.unsaved() or self.switching() or self.resizing() or self.covered():
            return
        panel = self.view.get("review")
        if panel and panel.get("written") and not panel["options"]:
            self.review.set_sensitive(False)
            self.enqueue({"op": "choose", "index": 0, "key": panel["key"], "frame": self.packet["frame"]})

    def show_answers(self, popover):
        if not self.view or self.resizing() or not (panel := self.view.get("review")):
            popover.popdown()
            return
        epoch, key = self.packet["epoch"], panel["key"]
        options = panel["options"]
        selected = panel.get("selected", [panel["picked"]])
        choices = []
        for index, label in enumerate(options):
            checked = index in selected
            detail = ("Remove" if checked else "Select") if panel.get("multiple") else f"Option {index + 1}"
            choices.append((label, detail, checked))

        def pick(index):
            popover.popdown()
            if (self.view and not self.refused and self.packet["epoch"] == epoch
                    and (current := self.view.get("review"))
                    and current["key"] == key and current["options"] == options and not self.switching()
                    and not self.resizing()
                    and not current.get("writing") and current.get("selected") == panel.get("selected")
                    and current.get("written") == panel.get("written")):
                self.review.set_sensitive(False)
                self.enqueue({"op": "choose", "key": key, "frame": self.packet["frame"], "index": index})

        self.review.set_sensitive(False)
        self.schedule_report()
        title = "Change answers" if panel.get("multiple") else "Choose an answer"
        if panel.get("defaults"):
            title = "Change a default"
        self.show_choices(popover, "Choose a decision" if panel.get("permission") else title, choices, pick)

    def show_terminal(self):
        if not self.view:
            return
        route = self.view.get("controls", {}).get("terminal", "resume")
        if (self.editor.is_focus() and self.editor.get_editable() and self.view["connected"]
                and self.editor.get_buffer().get_char_count()):
            route = "prompt"
        self.terminal(route)

    def terminal(self, route):
        if self.marked or self.refused or self.switching() or not self.view:
            return
        self.finish_edit()
        if self.replying():
            route = "resume"
        elif panel := self.view.get("review"):
            route = "requests" if panel["options"] or panel.get("writing") or panel.get("written") else "prompt"
            if panel.get("defaults"):
                route = "resume"
        buffer = self.editor.get_buffer()
        before = text_of(buffer)

        def offset(mark):
            return len(before[:buffer.get_iter_at_mark(mark).get_offset()].encode())

        intent = {"op": "terminal", "before": before, "route": route,
                  "anchor": offset(buffer.get_selection_bound()), "caret": offset(buffer.get_insert())}
        # Home must check the target seen at the click, even if an earlier
        # edit or resize is still waiting for its acknowledgement.
        if route in ("requests", "session"):
            intent["frame"] = self.packet["frame"]
        self.enqueue(intent)

    def finish_edit(self):
        if self.commit_source is not None:
            GLib.source_remove(self.commit_source)
            self.commit()

    def covered(self):
        return (self.menu_release is not None or self.picker is not None
                or any(menu.get_visible() for menu in self.popovers))

    def shortcut(self, controller, key, code, state):
        if self.root and self.covered():
            return False
        mods = state & Gtk.accelerator_get_default_mod_mask()
        ctrl = Gdk.ModifierType.CONTROL_MASK
        shift = Gdk.ModifierType.SHIFT_MASK
        if self.reader_find.composing or self.find_marked:
            return False
        if not self.marked and self.reader_find.shortcut(key, mods):
            return True
        if mods == Gdk.ModifierType.ALT_MASK and key in (Gdk.KEY_Left, Gdk.KEY_Right):
            return self.travel(key == Gdk.KEY_Right)
        if (not self.marked and mods == ctrl | Gdk.ModifierType.ALT_MASK
                and key in (Gdk.KEY_f, Gdk.KEY_F)):
            self.find_in_reader()
            return True
        if key == Gdk.KEY_Escape and not mods and self.review_key and not self.marked:
            self.cancel_review()
            return True
        if (mods == ctrl | Gdk.ModifierType.ALT_MASK and key == Gdk.KEY_c
                and self.reader.has_focus() and not self.marked):
            return self.copy_selected_block(self.reader_version)
        if self.marked or mods not in (ctrl, ctrl | shift):
            return False
        if key in (Gdk.KEY_z, Gdk.KEY_Z, Gdk.KEY_y) and self.editor.has_focus():
            if self.editor.get_editable():
                self.finish_edit()
                self.enqueue({"op": "undo", "redo": bool(mods & shift) or key == Gdk.KEY_y})
        elif key in (Gdk.KEY_plus, Gdk.KEY_equal, Gdk.KEY_minus):
            self.scale(-10 if key == Gdk.KEY_minus else 10)
        elif mods == ctrl | shift and key in (Gdk.KEY_p, Gdk.KEY_P):
            self.pin()
        elif mods == ctrl | shift and key in (Gdk.KEY_o, Gdk.KEY_O):
            self.pick_paths(None, False)
        elif mods == ctrl | shift and key in (Gdk.KEY_Return, Gdk.KEY_KP_Enter):
            if self.review_key and self.view:
                self.preview_answer()
            elif self.view:
                if self.replying():
                    self.review_reply(False)
                elif self.view.get("launch") and not self.unsaved():
                    self.navigate("prompt")
        elif key == Gdk.KEY_k and self.go.get_visible():
            self.go.popup()
        elif key == Gdk.KEY_r and self.respond.get_visible():
            self.change_document(True)
        elif key == Gdk.KEY_n and self.new_prompt.get_visible():
            self.change_document(False)
        elif mods == ctrl | shift and key in (Gdk.KEY_s, Gdk.KEY_S):
            self.toggle_sidebar()
        elif mods == ctrl | shift and key in (Gdk.KEY_f, Gdk.KEY_F) and self.current_results() and self.view.get("filters"):
            self.sessions()
            self.filter.popup()
        elif key == Gdk.KEY_f and self.view:
            self.find_text()
        elif key == Gdk.KEY_l and self.editor.get_editable():
            self.editor.grab_focus()
        else:
            return False
        return True

    def find_text(self):
        if self.refused or self.marked or self.find_marked or self.reader_find.composing or self.switching():
            return
        if self.review_key or self.replying():
            self.find_in_reader()
        elif self.view:
            self.sessions()

    def find_in_reader(self, *_):
        if self.view and not self.marked and self.reader.get_buffer().get_char_count():
            self.go.popdown()
            if not self.review_key and not self.replying():
                self.narrow_reader = True
                self.flow()
            self.reader_find.open()

    def show_items(self, popover):
        if not self.current_results():
            return
        epoch, frame = self.packet["epoch"], self.packet["frame"]
        if self.view.get("requests"):
            choices = [(item["label"], "", item["selected"]) for item in self.view["requests"]]
            self.show_choices(popover, "Requests", choices, lambda i: self.select_request(epoch, frame, i))
            return
        choices = [(item["label"], "", False) for item in self.view.get("workers", [])]
        self.show_choices(popover, "Mission workers", choices, lambda i: self.inspect_worker(None, epoch, frame, i))

    def select_request(self, epoch, frame, index):
        self.item_picker.popdown()
        if (not self.current_results() or self.packet["epoch"] != epoch or self.packet["frame"] != frame
                or not self.view["connected"] or self.view.get("controls", {}).get("page") != 3
                or not 0 <= index < len(self.view.get("requests", []))):
            return
        self.open_reader({"op": "request", "frame": frame, "index": index})

    # [queue.changed] Only follow links in the view that supplied the button.
    def follow(self, _, epoch, frame, index):
        if (not self.current_results() or self.packet["epoch"] != epoch or self.packet["frame"] != frame
                or not self.view["connected"] or not 0 <= index < len(page_actions(self.view))):
            return
        self.open_reader({"op": "follow", "frame": frame, "index": index})

    def inspect_worker(self, _, epoch, frame, index):
        self.item_picker.popdown()
        if (not self.current_results() or self.packet["epoch"] != epoch or self.packet["frame"] != frame
                or not self.view["connected"] or self.view.get("controls", {}).get("page") != 4
                or not 0 <= index < len(self.view.get("workers", []))):
            return
        self.open_reader({"op": "worker", "frame": frame, "index": index})

    def delivery_action(self, target, show):
        if (not self.current_results() or self.unsaved() or self.resizing() or self.covered()
                or self.delivery_target is not target):
            return
        epoch, frame = self.packet["epoch"], self.packet["frame"]
        notice = self.view.get("delivery")
        if not notice or notice["waiting"] or target != (epoch, notice):
            return
        if show:
            if not notice["problem"] and notice.get("session"):
                self.read_session(epoch, frame, notice["session"])
        else:
            self.enqueue({"op": "dismiss_delivery", "frame": frame})

    def show_delivery(self):
        notice = self.view.get("delivery")
        visible = bool(notice and not self.view.get("review") and not self.replying())
        self.delivery.set_visible(visible)
        if not visible:
            self.delivery_target = self.last_delivery = None
            return
        target = (self.packet["epoch"], notice)
        if target != self.delivery_target:
            # A press that ended on a retired control cannot reach a
            # different session. Keep the widgets on unrelated updates.
            self.delivery_target = target
            for old in (self.show_start, self.dismiss_result):
                if old:
                    self.delivery.remove(old)
            self.show_start = Gtk.Button(label="Show session")
            self.show_start.connect("clicked", lambda *_: self.delivery_action(target, True))
            self.dismiss_result = Gtk.Button(label="Dismiss")
            self.dismiss_result.update_property([Gtk.AccessibleProperty.LABEL], ["Dismiss delivery status"])
            self.dismiss_result.connect("clicked", lambda *_: self.delivery_action(target, False))
            self.delivery.append(self.show_start)
            self.delivery.append(self.dismiss_result)
        available = self.current_results() and not self.resizing() and not self.unsaved()
        self.show_start.set_visible(not notice["waiting"] and not notice["problem"] and bool(notice.get("session")))
        self.show_start.set_sensitive(available and self.view["connected"])
        self.dismiss_result.set_visible(not notice["waiting"])
        self.dismiss_result.set_sensitive(available)
        self.result.set_text(notice["title"])
        self.advice.set_text(notice["detail"])
        self.advice.set_visible(notice["problem"])
        self.result.update_property([Gtk.AccessibleProperty.DESCRIPTION], [notice["detail"]])
        message = notice["title"] + " " + notice["detail"]
        self.delivery_message.set_tooltip_text(message)
        if message != self.last_delivery and self.app.window.is_active():
            self.last_delivery = message
            if hasattr(self.result, "announce"):
                self.result.announce(message, Gtk.AccessibleAnnouncementPriority.MEDIUM)

    def read_session(self, epoch, frame, session):
        if (self.current_results() and self.packet["epoch"] == epoch and self.packet["frame"] == frame
                and self.view["connected"] and any(row["id"] == session for row in self.view["rows"])):
            self.open_reader({"op": "read", "frame": frame, "session": session})

    def show_sections(self, popover):
        if not self.view or self.marked or self.refused:
            return
        controls = self.view.get("controls", {})
        epoch, frame = self.packet["epoch"], self.packet["frame"]
        entries = []

        def add(title, action, group="", selected=False):
            entries.append(((title, group, selected), action))

        for entry in controls.get("choices", []):
            here = controls["page"] == entry["page"]
            returning = here and self.view.get("worker")
            add("Back to Missions" if returning else entry["label"],
                lambda p=entry["page"]: self.browse(None, frame, p, epoch), selected=here and not returning)
        for index, entry in enumerate(self.view.get("requests", [])):
            add(entry["label"], lambda i=index: self.select_request(epoch, frame, i), "Request", entry["selected"])
        for index, entry in enumerate(self.view.get("workers", [])):
            add(entry["label"], lambda i=index: self.inspect_worker(None, epoch, frame, i), "Worker")
        for forward, title, key in ((False, "Back", "Left"), (True, "Forward", "Right")):
            if self.can_travel(forward):
                add(title, lambda direction=forward: self.travel(direction), "Reading · Alt+" + key)
        add("Find in reader…", self.find_in_reader)
        if self.can_pin_reader():
            title = "Replace reference copy" if self.reference else "Open reference copy"
            add(title, self.pin, "Read only · Ctrl Shift P")
        if not self.view["style"][6]:
            if self.zoom < 200:
                add("Larger text", lambda: self.change_reading(None, 10))
            if self.zoom > 100:
                add("Smaller text", lambda: self.change_reading(None, -10))
            add("Roomier rows" if self.compact else "Compact rows", lambda: self.change_reading(None, 0))
        if self.insertion():
            add("Insert file paths…", lambda: self.pick_paths(None, False))
            add("Insert folder paths…", lambda: self.pick_paths(None, True))

        if self.current_results() and self.view["connected"]:
            for row in self.view["rows"]:
                add(row["title"], lambda key=row["id"]: self.read_session(epoch, frame, key),
                    f"Session · {row['client']} · {row['folder']}")

        def pick(index):
            popover.popdown()
            if (self.view and not self.marked and not self.refused and self.packet["epoch"] == epoch
                    and self.packet["frame"] == frame and not self.switching()):
                entries[index][1]()

        self.show_choices(popover, "Go to", [choice for choice, _ in entries], pick)

    def change_reading(self, _, change):
        self.go.popdown()
        if self.view:
            if change:
                self.scale(change)
            else:
                self.density()

    def browse(self, _, frame, page, epoch=None):
        self.go.popdown()
        if (not self.view or self.marked or self.refused or self.packet["frame"] != frame
                or (epoch is not None and self.packet["epoch"] != epoch)):
            return
        self.open_reader({"op": "browse", "page": page, "frame": frame})

    def open_reader(self, intent):
        self.narrow_reader = True
        self.enqueue(intent)
        self.flow()
        self.reader.grab_focus()

    def summary(self):
        if self.view and self.view.get("controls", {}).get("choices"):
            self.browse(None, self.packet["frame"], 0)

    def reading_session(self):
        if self.view.get("review"):
            return None
        if self.showing_session():
            return self.view["selected"]
        return (self.view.get("worker") or {}).get("session")

    def showing_session(self):
        return self.view["selected"] is not None and self.view.get("controls", {}).get("page", 1) in (1, 2)

    def show_pages(self, split, fallback):
        controls = self.view.get("controls", {})
        pages = [(entry["page"], entry["label"]) for entry in controls.get("toolbar", [])]
        # Activity and Latest answer can keep their labels when a
        # different session takes over the reader. Retire those buttons,
        # but keep keyboard focus across updates to the same session.
        target = (self.packet["epoch"], self.view["selected"], pages)
        if target != self.direct_pages:
            self.direct_pages = target
            for button in self.page_buttons.values():
                self.page_bar.remove(button)
            self.page_buttons.clear()
            for number, title in pages:
                button = Gtk.ToggleButton(label=title)
                button.set_focus_on_click(False)
                button.connect("clicked", self.visit_page, number)
                self.page_bar.append(button)
                self.page_buttons[number] = button
        for number, button in self.page_buttons.items():
            button.set_active(controls["page"] == number)
        # Keep the strip out of the window's minimum width. A narrow window
        # can drop it and keep the same actions in Go to.
        direct = bool(pages) and (split or self.collapsed) and not self.replying() and not self.review_key
        if direct:
            base = self.topbar.measure(Gtk.Orientation.HORIZONTAL, -1).minimum
            width = self.page_bar.measure(Gtk.Orientation.HORIZONTAL, -1).natural
            if self.home.get_visible():
                base -= self.home.measure(Gtk.Orientation.HORIZONTAL, -1).minimum
            direct = self.width >= base + width + 18
        self.page_strip.set_visible(direct)
        self.home.set_visible(fallback and not direct)

    def visit_page(self, button, number):
        if (not self.current_results() or self.page_buttons.get(number) != button
                or not self.page_strip.get_visible() or not self.view["connected"]):
            return
        controls = self.view.get("controls", {})
        button.set_active(controls.get("page") == number)
        if any(page["page"] == number for page in controls.get("toolbar", [])):
            self.open_reader({"op": "browse", "frame": self.packet["frame"], "page": number})

    def build_panes(self):
        self.panes = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL, vexpand=True)
        self.panes.connect("notify::position", self.split_changed)
        self.panes.set_resize_start_child(False)
        self.panes.set_shrink_start_child(False)
        self.panes.set_shrink_end_child(False)
        self.panes.set_wide_handle(True)

    def bounded_split(self, position):
        return max(self.panes.props.min_position, min(position, self.panes.props.max_position))

    def split_changed(self, panes, _):
        # Only the reader resizes. GTK may clamp the previous position to
        # a new limit before Home receives the resize. A drag or keyboard
        # move can arrive on either side of that notification.
        previous, self.split_position = self.split_position, panes.get_position()
        if self.last_split and self.split_position != self.bounded_split(previous):
            self.preferred_split = self.split_position

    def layout_split(self, width):
        # Restore a temporarily constrained divider even if the wider
        # layout still uses the same default. Ignore our own notification.
        target = self.preferred_split or width
        if width and (width != self.last_split or self.panes.get_position() != self.bounded_split(target)):
            self.last_split = 0
            self.panes.set_position(target)
        self.last_split = width

    def flow(self):
        width = self.view["style"][6]
        narrow = width == 0
        panel = self.view.get("review")
        reviewing = panel is not None
        replying = self.replying()
        buttons = self.view.get("conversation", {})
        mode = "collapsed" if self.collapsed else "reading" if self.narrow_reader else "sessions"
        panes = self.view["layout"][mode]
        detail = not panes["list"]
        browsing = not reviewing and not replying
        self.app.describe_search()
        split = panes["list"] and panes["reader"]
        self.item_picker.set_label("Requests" if self.view.get("requests") else "Workers")
        picker = panes.get("picker", panes.get("workers", False))
        self.item_picker.set_visible(self.choosing(self.item_picker) or (picker and not self.view.get("worker")))
        self.missions.set_visible(picker and bool(self.view.get("worker")))
        self.respond.set_visible(panes["reply"])
        self.steer.set_visible(not reviewing and bool(buttons.get("steer")))
        change = (buttons.get("pending") or {}).get("change")
        self.resolve.set_visible(replying and not reviewing and change in ("withdraw", "new"))
        if change:
            self.resolve.set_label("Withdraw…" if change == "withdraw" else "New reply…")
            self.resolve.set_tooltip_text("Review withdrawing this queued reply" if change == "withdraw"
                                          else "Review clearing this unconfirmed reply")
        self.new_prompt.set_visible(replying and not reviewing)
        self.collapse.set_visible(split)
        self.find.set_visible(not detail)
        self.filter.set_visible(not detail and bool(self.view.get("filters")))
        self.spacing.set_visible(panes["density"] and not narrow)
        self.smaller.set_visible(not narrow)
        self.larger.set_visible(not narrow)
        self.compose.set_visible(panes["editor"])
        self.go.set_visible(self.choosing(self.go) or browsing)
        # A narrow footer clips the model and folder between the buttons.
        # Keep a single status label for both layouts, including recovery.
        parent = self.root if narrow else self.footer
        if self.info.get_parent() != parent:
            self.info.get_parent().remove(self.info)
            parent.insert_child_after(self.info, self.answers if narrow else self.destination)
            self.review.set_hexpand(narrow)
            self.review.set_halign(Gtk.Align.END if narrow else Gtk.Align.FILL)
        self.destination.set_visible(self.choosing(self.destination) or (not reviewing and bool(self.view.get("destinations"))))
        self.cancel.set_visible(reviewing and not panel.get("saving"))
        later = reviewing and panel.get("defaults")
        self.cancel.set_label("Done" if self.copy_link else "Later" if later else "Cancel")
        self.cancel.set_tooltip_text("Return to the reader" if self.copy_link else
                                     "Return to the prompt without saving" if later else "Cancel review")
        choosing = reviewing and not panel.get("writing")
        self.unread.set_visible(choosing and not panel["complete"])
        self.answers.set_visible(self.choosing(self.answers) or (choosing and bool(panel["options"])))
        self.edit_answer.set_visible(bool(choosing and panel.get("written") and not panel["options"]))
        self.sidebar.set_visible(panes["list"])
        if not panes["reader"]:
            self.reader_find.close()
        self.reading.set_visible(panes["reader"])
        self.transcript.set_visible(panes["reader"])
        values = self.view.get("balances", [])
        self.balances.set_visible(panes["balances"])
        if self.readings != values:
            self.readings = values
            while item := self.balances.get_first_child():
                self.balances.remove(item)
            for value in values:
                column = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
                client = Gtk.Label(label=value["client"], xalign=0)
                client.add_css_class("session-meta")
                column.append(client)
                label = Gtk.Label(label=value["label"], xalign=0)
                label.add_css_class("session-title")
                label.add_css_class("balance")
                column.append(label)
                if value["left"] is not None:
                    gauge = Gtk.ProgressBar(fraction=value["left"] / 100)
                    gauge.update_property([Gtk.AccessibleProperty.LABEL],
                                          [value["client"] + " weekly usage remaining"])
                    column.append(gauge)
                self.balances.append(column)
        self.sidebar.set_size_request(200 if split else -1, -1)
        self.reading.set_size_request(300 if split else -1, -1)
        self.layout_split(width if split else 0)
        self.sidebar.set_hexpand(narrow)
        self.back.set_visible(panes["back"])
        self.show_pages(split, not detail and (narrow or self.view["selected"] is not None))
        self.schedule_report()

    @staticmethod
    def highlight(label, text, ranges):
        label.set_text(text)
        attrs = Pango.AttrList()
        limit = len(text.encode())
        for first, last in ranges:
            if 0 <= first < last <= limit:
                # Pango and Home both use byte offsets. Text always stays literal.
                for attr in (Pango.attr_underline_new(Pango.Underline.SINGLE),
                             Pango.attr_weight_new(Pango.Weight.BOLD)):
                    attr.start_index = first
                    attr.end_index = last
                    attrs.insert(attr)
        label.set_attributes(attrs)

    def render_rows(self):
        rows = self.view["rows"]
        query = self.view["query"]
        section = self.view.get("filter", 0)
        filtering = self.list_query != query or self.list_filter != section
        if self.rows != rows or filtering:
            adjustment = self.sidebar.get_vadjustment()
            top = self.list.get_row_at_y(int(adjustment.get_value()))
            position = None
            if top and 0 <= top.get_index() < len(self.rows):
                position = (self.rows[top.get_index()]["id"], adjustment.get_value() - top.get_allocation().y)
            if filtering:
                if not self.list_query and not self.list_filter:
                    self.unfiltered_position = position
                self.list_query = query
                self.list_filter = section
                position = None if query or section else self.unfiltered_position
                if not query and not section:
                    self.unfiltered_position = None
                adjustment.set_value(0)
            self.rows = rows
            while len(self.row_widgets) > len(rows):
                self.list.remove(self.row_widgets.pop()[0])
            for index, data in enumerate(rows):
                if index == len(self.row_widgets):
                    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
                    entry = Gtk.Box(spacing=8)
                    entry.add_css_class("session")
                    icon = Gtk.Label(valign=Gtk.Align.CENTER, accessible_role=Gtk.AccessibleRole.PRESENTATION)
                    icon.add_css_class("session-mark")
                    entry.append(icon)
                    entry.append(box)
                    labels = []
                    for role in ("title", "meta"):
                        label = Gtk.Label(xalign=0, ellipsize=Pango.EllipsizeMode.END)
                        label.add_css_class("session-" + role)
                        labels.append(label)
                        box.append(label)
                    extra = Gtk.Label(xalign=0, ellipsize=Pango.EllipsizeMode.MIDDLE)
                    extra.add_css_class("session-meta")
                    box.append(extra)
                    box.set_hexpand(True)
                    labels[0].set_hexpand(True)
                    row = Gtk.ListBoxRow(child=entry)
                    self.row_widgets.append((row, *labels, icon, extra))
                    self.list.append(row)
                row, title, meta, icon, extra = self.row_widgets[index]
                # The text and accessible name carry the full status even
                # without a desktop icon theme or a symbolic SVG loader.
                icon.set_text(self.MARKS.get(data["status"], "·"))
                cues = data.get("cues", 2 if data["status"] == "Needs you" else 0)
                owner = icon.get_parent()
                if cues & 2:
                    icon.add_css_class("attention")
                    title.add_css_class("attention")
                else:
                    icon.remove_css_class("attention")
                    title.remove_css_class("attention")
                if cues & 1:
                    owner.add_css_class("group-start")
                else:
                    owner.remove_css_class("group-start")
                excerpt = data.get("excerpt", {})
                location = data.get("context")
                inline = self.compact and not (cues & 4 or excerpt or location)
                box = title.get_parent()
                box.set_orientation(Gtk.Orientation.HORIZONTAL if inline else Gtk.Orientation.VERTICAL)
                box.set_spacing(8 if inline else 2)
                meta.set_xalign(1 if inline else 0)
                meta.set_ellipsize(Pango.EllipsizeMode.MIDDLE if location and not excerpt else Pango.EllipsizeMode.END)
                meta.set_width_chars(len(data["status"]) if inline else -1)
                extra.set_visible(bool(location and excerpt))
                extra.set_text(location or "")
                description = [data["title"], data["status"], data["client"], location, excerpt.get("text")]
                row.update_property([Gtk.AccessibleProperty.LABEL], [", ".join(filter(None, description))])
                self.highlight(title, data["title"], data.get("marks", []))
                info = f'{data["status"]}  ·  {data["client"]}'
                subtitle = data["status"] if inline else (location or info)
                self.highlight(meta, excerpt.get("text", subtitle), excerpt.get("ranges", []))
                row.set_tooltip_text("\n".join([info, data["folder"], data["summary"]]))
                if position and data["id"] == position[0]:
                    def restore(_, __, row=row):
                        if self.rows is rows and row.get_parent() is not None:
                            frame = row.get_allocation()
                            adjustment.set_value(frame.y + min(frame.height - 1, position[1]))
                        return False
                    self.sidebar.add_tick_callback(restore)
        selected = self.view["selected"] if self.showing_session() else None
        row = next((w[0] for w, d in zip(self.row_widgets, rows) if d["id"] == selected), None)
        self.list.select_row(row)

    def selected_block(self):
        if not self.view or not self.reader_key:
            return None
        bounds = self.reader.get_buffer().get_selection_bounds()
        if not bounds:
            return None
        # The displayed buffer includes one character per child anchor.
        # Review buttons replace the ordinary links for this document.
        _, _, paragraphs, links, _ = self.reader_key
        return reader_block(paragraphs, bounds[0].get_offset(), bounds[1].get_offset(), links)

    def copy_selected_block(self, version):
        if version != self.reader_version or not self.reader.get_mapped():
            return False
        text = self.selected_block()
        if not text:
            return False
        self.reader.get_clipboard().set(text)
        return True

    def block_changed(self, buffer, *_):
        if buffer == self.reader.get_buffer():
            self.copy_block.set_enabled(self.selected_block() is not None)

    def choose_inline(self, _, epoch, frame, index):
        if (not self.view or self.refused or self.switching() or self.marked or self.resizing()
                or self.covered() or self.packet["epoch"] != epoch or self.packet["frame"] != frame
                or not self.view["connected"] or not (panel := self.view.get("review"))
                or panel["key"] != self.review_key or panel.get("writing")
                or not 0 <= index < len(panel.get("choices", []))):
            return
        choice = panel["choices"][index]["choice"]
        if not 0 <= choice < len(panel["options"]):
            return
        self.review.set_sensitive(False)
        self.enqueue({"op": "choose", "key": panel["key"], "frame": frame, "index": choice})

    def bind_reader_links(self, links, source, buffer=None):
        focused = next((i for i, b in enumerate(self.reader_buttons) if b.is_focus()), None)
        for button in self.reader_buttons:
            self.reader.remove(button)
        self.reader_buttons.clear()
        if buffer is not None:
            self.reader.set_buffer(buffer)
        for index, anchor in self.reader_anchors:
            button = Gtk.Button(label=links[index]["label"], margin_start=8)
            button.add_css_class("flat")
            button.add_css_class("link")
            button.add_css_class("reader-action")
            if self.review_key:
                option = self.view["review"]["options"][links[index]["choice"]]
                button.update_property([Gtk.AccessibleProperty.LABEL], [f"{links[index]['label']} · {option}"])
                button.connect("clicked", self.choose_inline, *source, index)
            else:
                button.connect("clicked", self.follow, *source, index)
            self.reader.add_child_at_anchor(button, anchor)
            self.reader_buttons.append(button)
        if focused is not None and (buffer is None or self.review_key):
            if focused < len(self.reader_buttons):
                self.reader_buttons[focused].grab_focus()
            else:
                self.reader.grab_focus()

    def render_reader(self):
        view = self.view
        section = view.get("controls", {}).get("page")
        request = next((i for i, item in enumerate(view.get("requests", [])) if item["selected"]), None)
        selected = ((self.review_key, bool(view["review"].get("writing"))) if self.review_key else
                    (section, view.get("mission"), self.reading_session(), request))
        links = page_actions(view)
        if self.review_key:
            panel = view["review"]
            choices = panel.get("choices", [])
            if panel.get("resolution") and (
                    choices or panel.get("defaults") or panel.get("permission") or panel.get("writing")
                    or panel.get("options") or panel.get("written") or panel.get("selected")
                    or panel.get("confirm") not in ("Withdraw reply", "Start empty")):
                raise ValueError("invalid pending reply")
            if panel.get("saving") and not panel.get("defaults"):
                raise ValueError("unexpected saving indicator")
            if panel.get("defaults"):
                saving = panel.get("saving")
                if (panel.get("permission") or panel.get("multiple") or panel.get("written")
                        or panel.get("writing") or panel["picked"] is not None or panel.get("selected")
                        or len(choices) != len(panel["options"]) or (saving and (panel["ready"] or choices))
                        or panel["confirm"] != ("Saving…" if saving else "Save defaults")):
                    raise ValueError("invalid setup review")
            if panel.get("permission") and (
                    not 2 <= len(panel["options"]) <= 4 or panel.get("multiple") or panel.get("written")
                    or panel.get("writing") or panel["confirm"] != "Send decision"):
                raise ValueError("invalid permission review")
            if (links or (choices and panel.get("writing"))
                    or len({link["choice"] for link in choices}) != len(choices)
                    or any(not 0 <= link["choice"] < len(panel["options"])
                           or link["choice"] == panel["picked"] for link in choices)):
                raise ValueError("unknown answer choice")
            links = choices
        elif any("choice" in link for link in links):
            raise ValueError("answer outside a question")
        source = (self.packet["epoch"], self.packet["frame"]) if links else None
        visit = view.get("visits", {}).get("current", 0)
        selected = (visit, selected)
        key = (view["style"], selected, view["reader"], links, source)
        if key == self.reader_key:
            return
        previous, self.reader_key = self.reader_key, key
        if previous and key[:-1] == previous[:-1]:
            # Typing a draft produces a new frame. Retire its old actions,
            # but keep the text buffer, selection, and find highlights.
            self.bind_reader_links(links, source)
            return
        same = self.reader_id == selected
        old = self.reader.get_buffer()
        scroll = self.transcript.get_vadjustment()
        offset = scroll.get_value() if same else 0
        returning = self.reader_offsets.pop(visit, None) if visit and not same else None
        if not same and self.reader_visit and scroll.get_value() > 0:
            # Remember the visible line, not its text. A return after a
            # resize can place it at the top even if the wrap changed.
            _, line = self.reader.get_iter_at_location(self.reader.get_left_margin(),
                                                        self.reader.get_visible_rect().y + 1)
            inset = scroll.get_value() - self.reader.get_iter_location(line).y
            if len(self.reader_offsets) >= 32:
                del self.reader_offsets[min(self.reader_offsets)]
            self.reader_offsets[self.reader_visit] = (hash(self.reader_id), line.get_offset(), inset)
        self.reader_id = selected
        self.reader_visit = visit
        buffer, anchors = reader_document(view, links, reader=self.reader)
        bounds = old.get_selection_bounds()
        if same and bounds:
            part = old.get_slice(*bounds, True)
            value = buffer.get_slice(*buffer.get_bounds(), True)
            start = bounds[0].get_offset()
            if not value.startswith(part, start):
                start = value.find(part)
            if start >= 0:
                buffer.select_range(buffer.get_iter_at_offset(start + len(part)), buffer.get_iter_at_offset(start))
        if not same:
            self.reader_find.close()
        elif old.get_slice(*old.get_bounds(), True) != buffer.get_slice(*buffer.get_bounds(), True):
            self.reader_find.invalidate()
        self.reader_anchors = anchors
        self.bind_reader_links(links, source, buffer)
        if self.reader_find.match:
            self.reader_find.highlight(self.reader_find.match)
        self.reader_version += 1
        menu = Gio.Menu()
        copy = Gio.MenuItem.new("Copy Text Block", None)
        copy.set_action_and_target_value("reader.block", GLib.Variant("t", self.reader_version))
        menu.append_item(copy)
        self.reader.set_extra_menu(menu)
        buffer.connect("mark-set", self.block_changed)
        self.block_changed(buffer)
        scroll.set_value(offset)
        # Re-measure before GTK snapshots the scrollbar for a shorter page.
        self.reader.queue_resize()
        if returning and returning[0] == hash(selected) and returning[1] < buffer.get_char_count():
            # GTK lays out long buffers in batches, sometimes over several
            # frames. Never clamp to the old page or override a manual scroll.
            deadline = GLib.get_monotonic_time() + 750_000

            def restore(*_):
                if (self.reader_id != selected or self.reader.get_buffer() != buffer
                        or self.reader_find.match or scroll.get_value() != 0):
                    return False
                line = buffer.get_iter_at_offset(returning[1])
                top = max(0, self.reader.get_iter_location(line).y + returning[2])
                if (top + scroll.get_page_size() > scroll.get_upper()
                        and GLib.get_monotonic_time() < deadline):
                    return True
                scroll.set_value(top)
                return False
            self.reader.add_tick_callback(restore)

    def sync_link(self, panel):
        target = None
        if panel and panel.get("address") is not None:
            index = panel["address"]
            rows = self.view["reader"]
            if (type(index) is not int or not 0 <= index < len(rows) or rows[index]["role"] != 4
                    or not rows[index]["text"] or panel["options"] or panel.get("writing")
                    or panel.get("defaults") or panel.get("permission") or panel.get("resolution")
                    or (panel["ready"] and panel["confirm"] != "Open in browser")):
                raise ValueError("invalid address review")
            target = (self.packet["epoch"], panel["key"], index, rows[index]["text"])
        if self.address_target == target:
            return
        if self.copy_link:
            self.root.remove(self.copy_link)
        self.address_target, self.copy_link = target, None
        if target is not None:
            self.copy_link = Gtk.Button(label="Copy link")
            self.copy_link.connect("clicked", self.copy_address, target)
            self.root.insert_child_after(self.copy_link, self.edit_answer)

    def copy_address(self, button, target):
        if (button != self.copy_link or target != self.address_target or not self.packet
                or self.switching() or self.refused or not self.reader.get_mapped() or not self.reader_key):
            return
        epoch, key, index, text = target
        displayed = self.reader_key[2]
        if (self.packet["epoch"] == epoch and self.review_key == key
                and index < len(displayed) and displayed[index]["text"] == text):
            self.reader.get_clipboard().set(text)
            self.info.set_text("Link copied")

    def review_panel(self, panel):
        key = panel["key"] if panel else None
        self.sync_link(panel)
        changed = self.review_key != key
        if changed:
            self.exposure = None
            self.review_key = key
            self.reader.update_property([Gtk.AccessibleProperty.LABEL],
                                        [review_instruction(panel) if panel else "Session reader"])
        if panel and panel["options"]:
            n = panel["picked"]
            if panel.get("defaults"):
                self.answers.set_label("Change a default…")
            elif panel.get("permission"):
                self.answers.set_label("Choose a decision" if n is None else panel["options"][n])
            elif panel.get("multiple"):
                count = len(panel["selected"])
                self.answers.set_label(f"Change answers… ({count} selected)" if count else "Choose answers…")
            else:
                self.answers.set_label("Choose an answer" if n is None else f"Answer {n + 1}")
        if changed and not self.picker:
            self.flow()
            if panel:
                self.reader.grab_focus()
            else:
                self.editor.grab_focus()

    def review_area(self):
        if self.covered():
            return None
        if not self.visible or not self.reader.get_mapped() or not self.app.window.is_active():
            return None
        across = self.transcript.get_hadjustment()
        down = self.transcript.get_vadjustment()
        width = int(across.get_page_size())
        if (width < 1 or across.get_upper() - across.get_lower() > width
                or not self.reader.get_buffer().get_char_count()):
            return None
        # Count only rows of logical pixels that really fit inside the clip.
        extent = down.get_upper() - down.get_lower()
        start = down.get_value() - down.get_lower()
        end = start + down.get_page_size()
        height = math.ceil(extent)
        top = math.ceil(max(0, start))
        bottom = height if end >= extent else math.floor(end)
        if not 0 <= top < bottom <= height <= 0xffffffff:
            return None
        return {"width": width, "height": height, "top": top, "bottom": bottom}

    def show_unread(self):
        panel = self.view and self.view.get("review")
        if not panel or panel["complete"]:
            return
        self.reader.grab_focus()
        scroll = self.transcript.get_vadjustment()
        overlap = min(32, scroll.get_page_size() / 4)
        scroll.set_value(max(scroll.get_lower(), scroll.get_lower() + panel["through"] - overlap))

    def review_target(self):
        if not self.packet or not self.visible or not self.review.get_sensitive():
            return None
        box = self.review.get_allocation()
        return (self.packet["epoch"], self.packet["frame"], self.review_key,
                self.review.get_label(), box.x, box.y, box.width, box.height,
                self.review_area() if self.review_key else None)

    def start_press(self, *_):
        self.pressed = (object(), self.review_target())

    def end_press(self, *_):
        # Capture runs before Gtk.Button emits clicked. Forget a cancelled
        # press after dispatch, without clearing the next interaction.
        pressed = self.pressed

        def clear():
            if self.pressed is pressed:
                self.pressed = None
            return False

        GLib.idle_add(clear)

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
                .vapor-home .home-controls button {{ padding-left: 9px; padding-right: 9px; }}
                .vapor-home progressbar.horizontal trough {{ min-width: 40px; }}
                .vapor-home .session {{ padding: {pad}px 5px; }}
                .vapor-home .session-mark {{ min-width: 16px; min-height: 16px; font-size: 9pt; font-weight: 700; }}
                .vapor-home .session-mark.attention {{ border: 1px solid currentColor; border-radius: 20px; }}
                .vapor-home .session.group-start {{ box-shadow: inset 0 1px alpha(currentColor, 0.17); }}
                .vapor-home .session-title {{ font-size: {text_points(title)}pt; font-weight: 400; }}
                .vapor-home .session-title.attention, .vapor-home .session-title.balance {{ font-weight: 600; }}
                .vapor-home .session-meta {{ font-size: {text_points(meta)}pt; }}
                .vapor-home .composer {{ font-size: {text_points(body)}pt; }}
                .vapor-home button.reader-action {{ min-height: 0; min-width: 0; border: 0;
                    margin: 0; padding: {INLINE_PADDING}px 4px; font-weight: 600;
                    font-size: {text_points(body)}pt; }}
                .vapor-home .draft {{ border: 2px solid alpha(@theme_fg_color, 0.22); border-radius: 8px; }}
                .vapor-home .draft:focus-within {{ border-color: @theme_selected_bg_color; }}
                """
                self.style.load_from_data(css.encode())
            self.smaller.set_sensitive(self.zoom > 100)
            self.larger.set_sensitive(self.zoom < 200)
            self.spacing.set_label("Roomier" if self.compact else "Compact")
            panel = view.get("review")
            if self.picker and (self.refused or self.choice_version != self.choice_source()):
                self.picker.get_child().expire()
            self.render_rows()
            draft = view["draft"]
            route = "  ·  ".join(x for x in (draft["model"], draft["folder"]) if x)
            n = len(self.rows)
            unit = ("match" if n == 1 else "matches") if view["query"] else ("session" if n == 1 else "sessions")
            count = f"{n} {unit}"
            if view["query"]:
                count += f' in {view["total"]} ' + ("session" if view["total"] == 1 else "sessions")
            elif self.list_filter:
                count = f'{n} of {view["total"]} sessions'
            current = next((f["label"] for f in view.get("filters", []) if f["index"] == self.list_filter), "All")
            if self.list_filter:
                count += " · " + current
                self.filter.add_css_class("suggested-action")
            else:
                self.filter.remove_css_class("suggested-action")
            limited = bool(self.list_filter or view["query"])
            self.empty_list.set_text("Searching history…" if view.get("waiting") else
                                     "No matching sessions" if limited else "No sessions yet")
            self.clear_button.set_visible(limited)
            self.clear_button.set_label("All statuses" if self.list_filter else "Clear search")
            self.clear_button.set_sensitive(not self.refused)
            label = f"Filter sessions by status. Showing {current}, {n}"
            caption = f"Filter · {current}" if self.list_filter else "Filter"
            if self.filter.get_label() != caption:
                self.filter.set_label(caption)
            self.filter.update_property([Gtk.AccessibleProperty.LABEL], [label])
            self.filter.set_tooltip_text(label + " (Ctrl Shift F)")
            self.find.set_property("placeholder-text", "Search these sessions" if self.list_filter else "Find sessions")
            # The toolbar needs the current filter width and the query
            # that Home restored on return from the terminal.
            self.find.set_sensitive(not self.refused)
            if (not self.find_marked and not self.find.get_focus_child() and not self.find.has_focus()
                    and not self.waiting and not self.queue and self.find.get_text() != view["query"]):
                self.find.set_text(view["query"])
            self.review_panel(panel)
            self.sync_visits()
            self.flow()
            self.render_reader()
            self.filter.set_sensitive(not self.refused and not self.review_key and not self.replying())
            if view.get("waiting"):
                count += " · Searching history…"
            status = count if view["connected"] else "Offline · Saved view"
            buttons = view.get("conversation", {})
            replying = self.replying()
            message = f"{status}   {route}"
            if replying:
                message = buttons.get("status") or route
            writing = bool(panel and panel.get("writing"))
            if panel and view["connected"]:
                message = draft["model"] if writing else review_instruction(panel)
            if self.packet["error"]:
                message = "The view changed. Check it and try again."
            if self.refused:
                message = "Unsaved. Copy the draft before restoring."
            self.info.set_text(message)
            self.info.set_tooltip_text(message)
            available = not self.switching() and not self.refused
            self.show_delivery()
            self.editor.set_editable((not panel or writing) and draft["editable"] and available)
            self.hint.set_text("Write your answer…" if writing else "Write a reply…" if replying else "Describe a new task…")
            label = draft["model"] if replying or writing else "New session prompt"
            self.edit_answer.set_sensitive(available and not self.resizing())
            if self.copy_link:
                self.copy_link.set_sensitive(available and not self.resizing())
            self.answers.set_sensitive((available and not self.resizing()) or self.choosing(self.answers))
            self.editor.set_tooltip_text(label)
            self.editor.update_property([Gtk.AccessibleProperty.LABEL], [label])
            self.new_prompt.set_sensitive(available and bool(buttons.get("back")))
            self.item_picker.set_sensitive(self.choosing(self.item_picker) or (available and view["connected"]))
            self.missions.set_sensitive(available and view["connected"])
            self.respond.set_sensitive(available and bool(buttons.get("enter")))
            self.steer.set_sensitive(available and bool(buttons.get("steer")))
            enabled = draft["editable"] and view["connected"]
            controls = view.get("controls", {})
            action = controls.get("action", 2 if view.get("launch") else 1)
            can_review = buttons["send"] or buttons["queue"] if replying else action != 0
            preview = writing and bool(draft["text"].strip()) and not self.unsaved() and not self.resizing()
            check = bool(self.can_check_reply())
            self.resolve.set_sensitive(check)
            self.review.set_sensitive(self.refused or check or (available and enabled and (preview or (not panel and can_review))))
            label = {1: "Review in terminal", 2: "Review prompt…", 3: "Review answer…",
                     4: "Open in terminal"}.get(action, "Review prompt…")
            if action == 3 and view.get("permission"):
                label = "Review permission…"
            if replying:
                label = "Review queue…" if buttons["queue"] else "Review reply…"
                if pending := buttons.get("pending"):
                    label = "Check status" if pending["check"] else ("Checking…" if view["connected"] else "Offline")
                elif not draft["editable"]:
                    label = "Waiting…"
            if panel:
                label = panel["confirm"]
            self.review.set_label("Restore saved draft" if self.refused else label)
            self.go.set_sensitive(self.choosing(self.go) or (bool(controls.get("choices")) and not self.refused))
            self.home.set_sensitive(self.go.get_sensitive())
            self.sync_choice_buttons()
            self.resume.set_sensitive(not self.refused)
            if not (self.editing() or self.marked or self.refused or self.commit_source is not None):
                buffer = self.editor.get_buffer()
                text = draft["text"]
                if self.document != self.destination_key(view) or self.previous != text or text_of(buffer) != text:
                    self.document = self.destination_key(view)
                    self.previous = text
                    buffer.set_text(text)
                    restore_selection = True
                if restore_selection:
                    def point(key):
                        return buffer.get_iter_at_offset(len(text.encode()[:draft[key]].decode()))
                    buffer.select_range(point("caret"), point("anchor"))
                    self.editor.scroll_mark_onscreen(buffer.get_insert())
            self.fit_prompt()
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
        panel = self.view.get("review")
        if panel and panel.get("writing"):
            self.exposure = None
        elif panel:
            frame = self.packet["frame"]
            area = self.review_area()
            self.review.set_sensitive(area is not None and panel["through"] == area["height"]
                                      and panel["ready"] and not self.waiting and not self.refused)
            self.unread.set_sensitive(area is not None and
                                      not area["top"] <= panel["through"] < area["bottom"])
            if self.covered():
                message = "Close the menu to review"
            elif area is None:
                message = "Enlarge the window or use Terminal"
            elif panel.get("saving") or panel["complete"]:
                message = review_instruction(panel)
            else:
                message = f'{min(100, panel["through"] * 100 // area["height"])}% shown'
            self.info.set_text(message)
            self.info.set_tooltip_text(message)
            if self.exposure != (frame, area):
                self.exposure = (frame, area)
                self.write(0, {"op": "exposed", "frame": frame, "key": panel["key"], "area": area})
        seen = []
        if not panel and not self.covered() and self.sidebar.get_mapped():
            scroll = self.sidebar.get_vadjustment()
            lo = scroll.get_value()
            hi = lo + scroll.get_page_size()
            for data, (row, *_) in zip(self.rows, self.row_widgets):
                area = row.get_allocation()
                if area.y >= hi or len(seen) == 512:
                    break
                if area.y + area.height > lo:
                    seen.append(data["id"])
        reading = not self.covered() and self.transcript.get_mapped()
        reader = self.reading_session() if reading else None
        request = self.view.get("reveal") if reading and not panel and self.transcript.get_height() > 0 else None
        receipt = (self.packet["frame"], seen, reader, request)
        if self.receipt != receipt:
            self.receipt = receipt
            message = {"op": "presented", "frame": receipt[0], "rows": seen, "reader": reader}
            if request is not None:
                message["request"] = request
            self.write(0, message)
        return False


APP_ID = "town.vapor.Desktop"


class Desktop(Gtk.Application):
    def __init__(self, command):
        # X11 uses the program name for the window class. The desktop
        # entry and Wayland toplevel use the same application ID.
        GLib.set_prgname(APP_ID)
        GLib.set_application_name("Vapor")
        super().__init__(application_id=APP_ID)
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
        self.window.set_icon_name(APP_ID)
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
        self.search.set_focus_on_click(False)
        self.search.connect("clicked", self.find_text)
        self.overview = Gtk.Button(label="Overview", visible=False)
        self.overview.connect("clicked", lambda *_: self.home.metrics("overview"))
        bar.pack_start(self.overview)
        self.home.visit_bar = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, visible=False)
        self.home.visit_bar.add_css_class("linked")
        bar.pack_start(self.home.visit_bar)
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
        self.stack.connect("notify::visible-child", self.describe_search)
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

    def describe_search(self, *_):
        native = self.stack.get_visible_child() != self.terminal
        reader = native and (self.home.review_key or self.home.replying())
        hint = "Find in reader (Ctrl+F)" if reader else "Find a session (Ctrl+F)"
        if self.search.get_tooltip_text() != hint:
            self.search.set_tooltip_text(hint)

    def find_text(self, *_):
        if self.stack.get_visible_child() == self.terminal:
            self.send(b"\x06")
        elif self.home.view:
            self.home.find_text()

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
    status = app.run([APP_ID])
    sys.exit(app.failure or status)
