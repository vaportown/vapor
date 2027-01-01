# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Rex for the trial: the program itself from its maker, a client for its control socket, and a stand-in for its app."""
import base64, hashlib, json, os, platform, queue, shutil, socket, struct, subprocess, threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
TERMINAL = "com.superlogical.terminal."


def fetch(cache):
    """The program `rex`, as its maker published it. `rex.json` holds the version and the digests. The archive stays in
    `cache`, which may be GitHub's cache, but never becomes an artifact: anybody can download those."""
    pins = json.loads((HERE / "rex.json").read_text())
    name, digest = pins[f"{platform.system()}-{platform.machine()}"]
    archive, folder = cache / f"{pins['version']}-{name}", cache / "rex"
    if not archive.exists() or hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        cache.mkdir(parents=True, exist_ok=True)
        new = archive.with_suffix(".new")
        subprocess.run(["curl", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--retry", "3", "-o", new, pins["from"] + name], check=True)
        if hashlib.sha256(new.read_bytes()).hexdigest() != digest:
            raise SystemExit(f"{name} isn't the file that rex.json names")
        new.rename(archive)
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir()
    subprocess.run(["ditto", "-xk", archive, folder] if name.endswith(".zip") else ["tar", "-xzf", archive, "-C", folder], check=True)
    return next(p for p in folder.rglob("rex") if p.is_file() and os.access(p, os.X_OK))


class RexError(Exception):
    pass


class Rex:
    """A client for Rex's control API. `on_event(ns, message)` runs on the reading thread, so it must not call `call`."""

    def __init__(self, path, kind="cli", on_event=None):
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.settimeout(20)
        self.s.connect(path)
        self.buf, self.n, self.answers, self.gone = b"", 0, {}, None
        self.on_event, self.cond, self.out = on_event, threading.Condition(), threading.Lock()
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall(("GET /api/control HTTP/1.1\r\nHost: rex\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                        f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: rex.control.v1\r\n\r\n").encode())
        while b"\r\n\r\n" not in self.buf:
            self.more()
        head, self.buf = self.buf.split(b"\r\n\r\n", 1)
        if b" 101 " not in head.split(b"\r\n")[0]:
            raise RexError(head.decode(errors="replace"))
        self.send({"type": "hello", "api_revision": 31, "client": {
            "kind": kind, "name": "trial", "version": "0", **({"platform": "macos"} if kind == "app" else {})}})
        self.receive()
        self.s.settimeout(None)
        threading.Thread(target=self.read, daemon=True).start()

    def more(self):
        data = self.s.recv(1 << 20)
        if not data:
            raise EOFError("Rex closed the connection")
        self.buf += data

    def need(self, n):
        while len(self.buf) < n:
            self.more()
        data, self.buf = self.buf[:n], self.buf[n:]
        return data

    def frame(self, op, data):
        mask, n = os.urandom(4), len(data)
        size = bytes([0x80 | n]) if n < 126 else b"\xfe" + struct.pack(">H", n) if n < 65536 else b"\xff" + struct.pack(">Q", n)
        body = (int.from_bytes(data, "big") ^ int.from_bytes((mask * (n // 4 + 1))[:n], "big")).to_bytes(n, "big") if n else b""
        with self.out:
            self.s.sendall(bytes([0x80 | op]) + size + mask + body)

    def send(self, message):
        self.frame(1, json.dumps(message, separators=(",", ":")).encode())

    def receive(self):
        out = b""
        while True:
            a, b = self.need(2)
            op, n = a & 15, b & 127
            if n > 125:
                n = struct.unpack(*((">H", self.need(2)) if n == 126 else (">Q", self.need(8))))[0]
            data = self.need(n)
            if op == 8:
                raise EOFError(f"Rex closed: {data[2:200].decode(errors='replace')}")
            if op == 9:
                self.frame(10, data)
            if op > 7:
                continue
            out += data
            if a & 0x80:
                return json.loads(out)

    def read(self):
        try:
            while True:
                message, at = self.receive(), time.monotonic_ns()
                if message.get("type") == "response":
                    with self.cond:
                        self.answers[message["id"]] = message
                        self.cond.notify_all()
                elif self.on_event:
                    self.on_event(at, message)
        except (OSError, EOFError) as e:
            with self.cond:
                self.gone = str(e) or type(e).__name__
                self.cond.notify_all()

    def post(self, method, params=None):
        with self.cond:
            self.n += 1
            rid = str(self.n)
        self.send({"type": "request", "id": rid, "method": method, **({"payload": params} if params is not None else {})})
        return rid

    def result(self, rid, method):
        with self.cond:
            if not self.cond.wait_for(lambda: rid in self.answers or self.gone, 20):
                raise RexError(f"{method}: Rex gave no answer in 20 s")
            if rid not in self.answers:
                raise RexError(f"{method}: {self.gone}")
            message = self.answers.pop(rid)
        if message.get("error"):
            raise RexError(f"{method}: {message['error'].get('message')}")
        return message.get("payload") or {}

    def call(self, method, **params):
        return self.result(self.post(method, params), method)

    def close(self):
        try:
            self.s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.s.close()


THEMES = {"dark": {"foreground": "#d6deeb", "background": "#0f1419", "cursor": "#80a4c2", "scheme": "dark"},
          "light": {"foreground": "#24292f", "background": "#ffffff", "cursor": "#0550ae", "scheme": "light"}}
KEYS = {"enter": "enter", "esc": "escape", "tab": "tab", "space": "space", "up": "arrow_up", "down": "arrow_down", "left": "arrow_left",
        "right": "arrow_right", "backspace": "backspace", "delete": "delete", "home": "home", "end": "end", "pageup": "page_up", "pagedown": "page_down",
        "f4": "f4", "f6": "f6"}
NAMED = {"-": "minus", "=": "equal", "[": "bracket_left", "]": "bracket_right", "\\": "backslash", ";": "semicolon",
         "'": "quote", ",": "comma", ".": "period", "/": "slash", "`": "backquote", " ": "space"}
SHIFTED = dict(zip('~!@#$%^&*()_+{}|:"<>?', "`1234567890-=[]\\;',./"))


def key_event(key, mods):
    """A key as a keyboard with US letters reports it."""
    held, point, used, text = set(mods), 0, "", ""
    if key in KEYS:
        name = KEYS[key]
        if key == "space":
            point, text = 32, "" if held else " "
    else:
        plain = SHIFTED.get(key, key.lower())
        if plain != key:
            held.add("shift")
        name = (f"key_{plain}" if plain.isascii() and plain.isalpha() else f"digit_{plain}" if plain.isascii() and plain.isdigit()
                else NAMED.get(plain, "unidentified"))
        point, used = ord(plain) if len(plain) == 1 else 0, "shift" if "shift" in held else ""
        text = "" if {"ctrl", "super", "alt"} & held else key
    return {"key": name, "mods": "+".join(m for m in ("shift", "ctrl", "alt", "super") if m in held), "consumed_mods": used, "text": text,
            "unshifted_codepoint": point, "composing": False, "action": "press"}


class App:
    """A stand-in for Rex's app: one window that shows one group at a time, and one pane of it. It owns and sizes the panes
    that it shows, sends keys, taps, and pastes, keeps what a program copies, and does what Vapor asks an app for: bring a tab
    forward, or open a page."""

    def __init__(self, path, cols, rows):
        self.views, self.fitted, self.shown, self.pages, self.fronts, self.copies = {}, {}, None, [], [], []
        self.window = (cols, rows, 10, 20, "dark")
        self.todo, self.lock, self.fitting = queue.Queue(), threading.RLock(), threading.Lock()
        self.rex = Rex(path, "app", self.event)
        self.call = self.rex.call
        self.call("session.attach_all", event_scope="all")
        threading.Thread(target=self.work, daemon=True).start()

    # What Rex says and asks

    def event(self, at, message):
        body = message.get("payload") or {}
        inner = body.get("payload") or {}
        if body.get("type") == "client_perform_requested":
            self.todo.put((at, inner.get("call_id"), inner.get("action"), inner.get("args") or {}))
        elif body.get("type") == "session_event":
            what = inner.get("event") or {}
            if what.get("type") == "active_window_changed":
                # The moment in which a person sees another tab, when it is in the group that is shown.
                self.fronts.append((at, inner.get("session_id"), (what.get("payload") or {}).get("window_id")))
            elif what.get("type") == "session_view_changed" and inner.get("session_id") in self.views:
                self.todo.put((at, None, "look", {"session_id": inner["session_id"]}))
            elif what.get("type") == "block_event" and what["payload"].get("name") == "clipboard_written":
                self.copies.append(what["payload"]["payload"].get("text"))  # A long one comes without its text.

    def work(self):
        while True:
            at, call, action, args = self.todo.get()
            try:
                if action == "look":
                    self.look(args["session_id"])
                    continue
                if action == "client.update.status":
                    # The stand-in accepts session.select. Report the same
                    # to Vapor when it checks Remote Control during setup.
                    self.call("client.reply", call_id=call, result={})
                    continue
                known = action in ("session.select", "client.url.open")
                self.call("client.reply", call_id=call, **({"result": None} if known else {"error": {"code": "refused", "message": "Not in a trial"}}))
                if action == "client.url.open":
                    self.pages.append(args.get("url"))
                elif known and args:
                    self.show(args.get("session_id"), args.get("window_id"))
            except (RexError, OSError):
                pass  # The pane or Rex itself went away meanwhile. The journey sees that by itself.

    # What the window shows

    def look(self, group):
        self.took(group, self.call("session.view", session_id=group))

    def took(self, group, view):
        view = view.get("view") or view
        with self.lock:
            if "windows" in view and view.get("revision", 0) >= self.views.get(group, {}).get("revision", 0):
                self.views[group] = view
        if group == self.shown:
            self.fit(group)

    def fit(self, group):
        """Every pane fills the window, because this stand-in shows one at a time. Two threads come here: one at a time, or an older size
        could reach Rex last."""
        with self.fitting:
            with self.lock:
                cols, rows, w, h, theme = now = self.window
                panes = [b["block_id"] for tab in self.views[group].get("windows") or [] for b in blocks(tab)]
                new = [b for b in panes if self.fitted.get(b) != now]
                self.fitted.update({b: now for b in new})
            if new:
                self.call("session.own_block", session_id=group, block_ids=new, mode="take")
            for b in new:
                self.call(TERMINAL + "set_theme", session_id=group, block_id=b, args=THEMES[theme])
                self.call(TERMINAL + "resize", session_id=group, block_id=b, args={"columns": cols, "rows": rows, "cell_width_px": w, "cell_height_px": h})

    def show(self, group, tab=None):
        if group not in self.views:
            self.took(group, self.call("session.attach", session_id=group).get("view") or {})
        if tab and self.front(group)[0] != tab:
            self.call("session.focus_window", session_id=group, window_id=tab)
        self.shown = group
        self.look(group)

    def front(self, group=None):
        """The tab and the pane that a person who looks at this group has in front."""
        view = self.views.get(group or self.shown) or {}
        return next(((w["window_id"], w.get("focused_block_id")) for w in view.get("windows") or [] if w["window_id"] == view.get("active_window_id")), (None, None))

    def pane(self):
        self.look(self.shown)
        pane = self.front()[1]
        if not pane:
            raise RexError("no pane is in front")
        return {"session_id": self.shown, "block_id": pane}

    def text(self, pane=None):
        try:
            return self.call(TERMINAL + "format", **(pane or self.pane()), args={"format": "text"}).get("content", "")
        except RexError as error:
            if "block not found" not in str(error):
                raise
            return ""  # It closed in this moment.

    def resize(self, cols=None, rows=None, theme=None):
        old = self.window
        self.window = (cols or old[0], rows or old[1], *old[2:4], theme or old[4])
        self.fit(self.shown)

    # What a person does

    def key(self, key, *mods):
        self.call("client.key", **self.pane(), key=key_event(key, mods))

    def type(self, words):
        pane = self.pane()
        last = [self.rex.post("client.key", {**pane, "key": key_event(c, ())}) for c in words][-1]
        self.rex.result(last, "client.key")

    def paste(self, words):
        self.call("block.event", **self.pane(), event={"type": "paste", "payload": {"text": words}})

    def mouse(self, action, x, y):
        self.call("block.event", **self.pane(), event={"type": "mouse", "payload": {
            "action": action, "button": "left", "x": x, "y": y, "buttons": {} if action == "release" else {"left": True}, "mods": "",
            "pixel": {"x": x * self.window[2] + self.window[2] // 2, "y": y * self.window[3] + self.window[3] // 2}}})

    def click(self, x, y):
        self.mouse("press", x, y)
        self.mouse("release", x, y)

    def drag(self, start, end):
        self.mouse("press", *start)
        self.mouse("motion", *end)
        self.mouse("release", *end)

    def open(self, label, command, folder, group="Mine"):
        """A tab of the person's own that runs a program, and stays when it ends."""
        found = next((s for s, name, _ in self.tree() if name == group), None) or self.call("session.create", label=group)["session_id"]
        made = self.call("session.new_window", session_id=found, window_label=label, layout={"block": {
            "flavor": TERMINAL + "shell", "label": label, "options": {"cwd": str(folder), "command": command, "exit": {"on_completion": False}}}})
        self.show(found, made["window_id"])
        return found, made["window_id"]

    def front_tab(self):
        """The group and the tab in front of the person."""
        return self.shown, self.front()[0]

    def close(self, group, tab):
        self.call("session.close_window", session_id=group, window_id=tab)

    def tree(self):
        """Rex's groups: (ID, name, [(ID, name, [(ID, name) of each pane]) of each tab])."""
        out = []
        for group in self.call("session.list").get("sessions") or []:
            view = self.call("session.view", session_id=group["session_id"])
            tabs = (view.get("view") or view).get("windows") or []
            out.append((group["session_id"], group["label"], [
                (t["window_id"], t.get("label", ""), [(b["block_id"], b.get("label", "")) for b in blocks(t)]) for t in tabs]))
        return out


def blocks(tab):
    return [b for layer in tab.get("layers") or [] for b in layer.get("blocks") or []]
