# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Reads what a program wrote to its terminal, as `tap.py` recorded it, and draws the screen as text or as a picture."""
import html, re, struct, unicodedata

FONT = "Menlo, DejaVu Sans Mono, monospace"
CSI = re.compile(r"\x1b\[([<>=?]*)([0-9;:]*)([ -/]*)([@-~])")
STRING = re.compile(r"\x1b([\]_P^])(.*?)(?:\x07|\x1b\\)", re.S)


def wide(c):
    return 2 if unicodedata.east_asian_width(c) in "WF" else 1


def joins(c):
    return unicodedata.combining(c) or c in "\u200d\ufe0f\ufe0e" or unicodedata.category(c) in ("Mn", "Me", "Cf") \
        or 0x1F3FB <= ord(c) <= 0x1F3FF


class Screen:
    def __init__(self, cols=80, rows=24, cw=10, ch=20):
        self.cols, self.rows, self.cw, self.ch = cols, rows, cw, ch
        self.fg, self.bg, self.cursor_color = "#d6deeb", "#0f1419", None
        self.style = self.plain = (None, None, False, False, False)  # fg, bg, bold, dim, inverse
        self.clear()
        self.x = self.y = 0
        self.top, self.bottom, self.saved = 0, rows - 1, (0, 0, self.plain)  # the rows that scroll, and the cursor of `ESC 7`
        self.show, self.shape, self.alt, self.title = True, 0, False, ""
        self.sync, self.images, self.placed, self.odd = False, {}, {}, {}
        self.modes, self.rest = set(), ""
        self.shots = 0
        self.needs_alerts = 0

    def clear(self):
        self.grid = [[(" ", self.plain)] * self.cols for _ in range(self.rows)]

    def size(self, rows, cols, xp, yp):
        if (rows, cols) != (self.rows, self.cols):
            old = self.grid
            self.rows, self.cols = rows, cols
            self.clear()
            for y, row in enumerate(old[:rows]):
                self.grid[y][:min(cols, len(row))] = row[:cols]
            self.x, self.y = min(self.x, cols), min(self.y, rows - 1)
            self.top, self.bottom = 0, rows - 1
        if xp and yp:
            self.cw, self.ch = xp / cols, yp / rows

    def feed(self, text):
        """Returns whether a whole frame ended in here."""
        s, i, ended = self.rest + text, 0, False
        self.rest = ""
        while i < len(s):
            c = s[i]
            if c == "\x1b":
                if i + 1 >= len(s):
                    self.rest = s[i:]
                    break
                if s[i + 1] == "[":
                    m = CSI.match(s, i)
                    if not m:
                        if len(s) - i < 64:
                            self.rest = s[i:]
                            break
                        self.miss("CSI?", s[i:i + 20])
                        i += 2
                        continue
                    ended |= self.csi(*m.groups())
                    i = m.end()
                elif s[i + 1] in "]_P^":
                    m = STRING.match(s, i)
                    if not m:
                        self.rest = s[i:]
                        break
                    self.string(m.group(1), m.group(2))
                    i = m.end()
                else:
                    self.escape(s[i + 1])
                    i += 3 if s[i + 1] == "(" else 2
                continue
            i += 1
            if c == "\r":
                self.x = 0
            elif c == "\n":
                self.down()
            elif c == "\b":
                self.x = max(0, self.x - 1)
            elif c == "\t":
                self.x = min(self.cols - 1, (self.x // 8 + 1) * 8)
            elif c == "\x07":
                pass
            elif c < " " or c == "\x7f":
                self.miss("control", c)
            else:
                self.put(c)
        return ended

    def escape(self, c):
        if c == "7":
            self.saved = self.x, self.y, self.style
        elif c == "8":
            self.x, self.y, self.style = self.saved
            self.x, self.y = min(self.x, self.cols), min(self.y, self.rows - 1)
        elif c == "D":
            self.down()
        elif c not in "=>c\\(":
            self.miss("ESC", c)

    def down(self):
        if self.y == self.bottom:
            self.grid.insert(self.bottom + 1, [(" ", self.plain)] * self.cols)
            self.grid.pop(self.top)
        elif self.y + 1 < self.rows:
            self.y += 1

    def put(self, c):
        before = self.x - 1
        if before >= 0 and before < self.cols:
            if self.grid[self.y][before][0] == "" and before:
                before -= 1
            old = self.grid[self.y][before]
            if joins(c) or old[0].endswith("\u200d"):
                self.grid[self.y][before] = (old[0] + c, old[1])
                return
        n = wide(c)
        if self.x + n > self.cols:
            if "nowrap" in self.modes:
                self.x = self.cols - n
            else:
                self.x = 0
                self.down()
        self.grid[self.y][self.x] = (c, self.style)
        if n == 2:
            self.grid[self.y][self.x + 1] = ("", self.style)
        self.x += n

    def miss(self, kind, what):
        key = f"{kind} {what!r}"[:90]
        self.odd[key] = self.odd.get(key, 0) + 1

    def csi(self, mark, args, middle, end):
        n = [int(a.split(":")[0] or 0) if a else 0 for a in args.split(";")]
        one = n[0] or 1
        if mark == "?" and end in "hl":
            on = end == "h"
            for mode in n:
                if mode == 25:
                    self.show = on
                elif mode == 1049:
                    self.alt = on
                    self.clear()
                    self.placed.clear()
                elif mode == 2026:
                    self.sync = on
                    if not on:
                        self.shots += 1
                        return True
                elif mode == 7:
                    (self.modes.discard if on else self.modes.add)("nowrap")
                else:
                    (self.modes.add if on else self.modes.discard)(mode)
        elif not mark and not middle and end in "Hf":
            self.y = min(self.rows, one) - 1
            self.x = min(self.cols, (n[1] if len(n) > 1 else 1) or 1) - 1
        elif not mark and end == "K":
            a, b = {0: (self.x, self.cols), 1: (0, self.x + 1), 2: (0, self.cols)}[n[0]]
            for x in range(a, b):
                self.grid[self.y][x] = (" ", (None, self.style[1], False, False, False))
        elif not mark and end == "J":
            if n[0] in (2, 3):
                self.clear()
                self.placed.clear()
            else:
                self.csi("", "0", "", "K")
                for y in range(self.y + 1, self.rows):
                    self.grid[y] = [(" ", self.plain)] * self.cols
        elif not mark and not middle and end == "m":
            self.sgr(args)
        elif not mark and end in "ABCD":
            dx, dy = {"A": (0, -one), "B": (0, one), "C": (one, 0), "D": (-one, 0)}[end]
            first, last = self.top if self.y >= self.top else 0, self.bottom if self.y <= self.bottom else self.rows - 1
            self.x = max(0, min(self.cols - 1, self.x + dx))
            self.y = max(first, min(last, self.y + dy))
        elif not mark and not middle and end == "r":
            top, bottom = n[0] or 1, min((n[1] if len(n) > 1 else 0) or self.rows, self.rows)
            if top < bottom:
                self.top, self.bottom, self.x, self.y = top - 1, bottom - 1, 0, 0
        elif not mark and end == "G":
            self.x = min(self.cols, one) - 1
        elif middle == " " and end == "q":
            self.shape = n[0]
        elif end in "tucn" or (mark and end in "mq"):
            self.modes.add(f"CSI {mark}{args}{end}")
        else:
            self.miss("CSI", f"{mark}{args}{middle}{end}")
        return False

    def sgr(self, args):
        fg, bg, bold, dim, inv = self.style
        n = [int(a or 0) for a in args.replace(":", ";").split(";")]
        i = 0
        while i < len(n):
            a = n[i]
            if a == 0:
                fg, bg, bold, dim, inv = self.plain
            elif a == 1:
                bold = True
            elif a == 2:
                dim = True
            elif a == 7:
                inv = True
            elif a == 22:
                bold = dim = False
            elif a == 27:
                inv = False
            elif a in (38, 48):
                if n[i + 1] == 2:
                    color, i = "#%02x%02x%02x" % tuple(n[i + 2:i + 5]), i + 4
                else:
                    color, i = palette(n[i + 2]), i + 2
                fg, bg = (color, bg) if a == 38 else (fg, color)
            elif a == 39:
                fg = None
            elif a == 49:
                bg = None
            elif 30 <= a <= 37 or 90 <= a <= 97:
                fg = palette(a - 30 if a < 90 else a - 82)
            elif 40 <= a <= 47 or 100 <= a <= 107:
                bg = palette(a - 40 if a < 100 else a - 92)
            else:
                self.miss("SGR", str(a))
            i += 1
        self.style = (fg, bg, bold, dim, inv)

    def string(self, kind, body):
        if kind == "_" and body.startswith("G"):
            return self.picture(body[1:])
        if kind == "]":
            code, _, value = body.partition(";")
            if code in ("0", "1", "2"):
                self.title = value
            elif code == "12" and value != "?":
                self.cursor_color = value
            elif value == "?" or code in ("7", "8", "9", "22", "104", "110", "111", "112", "133", "7501"):
                self.modes.add(f"OSC {body[:60]}")
                if code == "7501":
                    fields = value.partition(";")[0].split(":")
                    if "state=blocked" in fields and "id=vapor-needs" in fields:
                        self.needs_alerts += 1
            else:
                self.miss("OSC", body[:60])
            return
        self.miss("string", kind + body[:30])

    def picture(self, body):
        head, _, data = body.partition(";")
        a = dict(p.split("=", 1) for p in head.split(",") if "=" in p)
        act = a.get("a", "t" if "i" in a or "f" in a else None)
        if act is None or ("m" in a and "a" not in a):
            act, a = self.going[0], {**self.going[1], **a}
        if act in ("t", "T", "f") and (a.get("m") == "1" or hasattr(self, "pieces")):
            self.pieces = getattr(self, "pieces", "") + data
            self.going = (act, {k: v for k, v in a.items() if k != "m"})
            if a.get("m") == "1":
                return
            data = self.pieces
            del self.pieces
        i = a.get("i")
        if act in ("t", "T"):
            self.images[i] = {"frames": [data], "a": a}
        elif act == "f" and i in self.images:
            self.images[i]["frames"].append(data)
        elif act == "p":
            self.placed[(i, a.get("p"))] = {"x": self.x, "y": self.y, "c": int(a.get("c", 1)), "r": int(a.get("r", 1))}
            if i not in self.images:
                self.miss("picture", f"placed without data: {i}")
        elif act == "d":
            how = a.get("d", "a")
            if how in "Aa":
                self.placed.clear()
                if how == "A":
                    self.images.clear()
            elif how in "iI":
                gone = [k for k in self.placed if k[0] == i and ("p" not in a or k[1] == a["p"])]
                for k in gone:
                    del self.placed[k]
                if how == "I":
                    self.images.pop(i, None)
            else:
                self.miss("picture", head[:60])
        elif act not in ("q", "a"):
            self.miss("picture", head[:60])

    def lines(self):
        return ["".join(c for c, _ in row).rstrip() for row in self.grid]

    def text(self):
        return "\n".join(self.lines()).rstrip("\n") + "\n"

    def svg(self):
        W, H = self.cw, self.ch
        w, h = self.cols * W, self.rows * H
        size = W / 0.60205
        base = H * 0.5 + size * 0.35
        out = [f'<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" '
               f'width="{w:g}" height="{h:g}" viewBox="0 0 {w:g} {h:g}">',
               f'<rect width="100%" height="100%" fill="{self.bg}"/>']
        fronts, backs = [], []
        for y, row in enumerate(self.grid):
            runs = []
            for x, (c, (fg, bg, bold, dim, inv)) in enumerate(row):
                ink, paper = fg or self.fg, bg
                if inv:
                    ink, paper = paper or self.bg, ink
                if paper:
                    backs.append(f'<rect x="{x * W:g}" y="{y * H:g}" width="{W + .3:g}" height="{H + .3:g}" fill="{paper}"/>')
                if c.strip():
                    shape = sprite(c, x * W, y * H, W, H, ink)
                    if shape:
                        fronts.append(shape)
                        continue
                    key = (ink, bold, dim)
                    if runs and runs[-1][0] == key and runs[-1][3] == x and c.isascii():
                        runs[-1][2].append(c)
                        runs[-1][3] = x + 1
                    else:
                        runs.append([key, x, [c], x + 1 if c.isascii() else -1])
            for (ink, bold, dim), x, cs, _ in runs:
                xs = " ".join(f"{(x + i) * W:g}" for i in range(len(cs)))
                fronts.append(f'<text x="{xs}" y="{y * H + base:g}" font-family="{FONT}" font-size="{size:.3f}" fill="{ink}"'
                              + (' font-weight="bold"' if bold else "") + (' opacity="0.5"' if dim else "")
                              + f' xml:space="preserve">{html.escape("".join(cs))}</text>')
        out += backs
        for (i, _), p in sorted(self.placed.items(), key=str):
            image = self.images.get(i)
            if image and image["a"].get("f") == "100":
                out.append(f'<image x="{p["x"] * W:g}" y="{p["y"] * H:g}" width="{p["c"] * W:g}" height="{p["r"] * H:g}" '
                           f'preserveAspectRatio="none" xlink:href="data:image/png;base64,{image["frames"][0]}"/>')
        out += fronts
        if self.show:
            ink = self.cursor_color or self.fg
            x, y = min(self.x, self.cols - 1) * W, self.y * H
            box = (x, y, W / 5, H) if self.shape in (5, 6) else (x, y + H * .9, W, H * .1) if self.shape in (3, 4) else (x, y, W, H)
            out.append('<rect x="%g" y="%g" width="%g" height="%g" fill="%s"%s/>' % (*box, ink, "" if self.shape > 2 else ' opacity="0.6"'))
        return "\n".join(out + ["</svg>"])


def palette(n):
    base = "1d1f21 cc6666 b5bd68 f0c674 81a2be b294bb 8abeb7 c5c8c6 666666 d54e53 b9ca4a e7c547 7aa6da c397d8 70c0b1 eaeaea".split()
    if n < 16:
        return "#" + base[n]
    if n < 232:
        n -= 16
        return "#%02x%02x%02x" % tuple(v and 55 + v * 40 for v in (n // 36, n // 6 % 6, n % 6))
    return "#" + "%02x" % (8 + (n - 232) * 10) * 3


ARMS = {"─": "lr", "│": "ud", "┌": "rd", "┐": "ld", "└": "ru", "┘": "lu", "├": "udr", "┤": "udl", "┬": "lrd", "┴": "lru",
        "┼": "lrud", "╭": "rd", "╮": "ld", "╰": "ru", "╯": "lu", "╴": "l", "╵": "u", "╶": "r", "╷": "d", "╌": "lr"}


def sprite(c, x, y, W, H, ink):
    """Terminals draw lines and blocks themselves, so that they join."""
    def box(a, b, w, h, o=1):
        return f'<rect x="{x + a:g}" y="{y + b:g}" width="{w:g}" height="{h:g}" fill="{ink}" opacity="{o}"/>'
    n = ord(c[0])
    if 0x2581 <= n <= 0x2588:
        part = H * (n - 0x2580) / 8
        return box(0, H - part, W, part)
    if 0x2589 <= n <= 0x258F:
        return box(0, 0, W * (0x2590 - n) / 8, H)
    if n == 0x2580:
        return box(0, 0, W, H / 2)
    if n == 0x2590:
        return box(W / 2, 0, W / 2, H)
    if 0x2591 <= n <= 0x2593:
        return box(0, 0, W, H, (n - 0x2590) / 4)
    if n == 0x2594:
        return box(0, 0, W, H / 8)
    if n == 0x2595:
        return box(W * 7 / 8, 0, W / 8, H)
    arms = ARMS.get(c)
    if arms:
        t = max(1, H / 18)
        cx, cy = W / 2, H / 2
        if c in "╭╮╰╯":
            ex, ey = (W if "r" in arms else 0), (H if "d" in arms else 0)
            return (f'<path d="M{x + ex:g} {y + cy:g} Q{x + cx:g} {y + cy:g} {x + cx:g} {y + ey:g}" '
                    f'fill="none" stroke="{ink}" stroke-width="{t:g}"/>')
        out = ""
        if "l" in arms:
            out += box(0, cy - t / 2, cx + t / 2, t)
        if "r" in arms:
            out += box(cx - t / 2, cy - t / 2, W - cx + t / 2, t)
        if "u" in arms:
            out += box(cx - t / 2, 0, t, cy + t / 2)
        if "d" in arms:
            out += box(cx - t / 2, cy - t / 2, t, H - cy + t / 2)
        return out
    return None


class Recording:
    """The screen of a program under `tap.py`, as far as it has written."""

    def __init__(self, path):
        self.path, self.at, self.held = path, 0, b""
        self.screen = Screen()
        # When the text or the size last changed, in nanoseconds of the clock that all parts share. The signs of sessions that work move
        # all the time, and they don't count.
        self.changed = 0
        self.over = None  # how the program ended

    def read(self, each=None):
        """Takes in what is new. `each(ns, screen)` sees every whole frame."""
        try:
            with open(self.path, "rb") as f:
                f.seek(self.at)
                data = f.read()
        except FileNotFoundError:
            return self.screen
        i = 0
        while i + 13 <= len(data):
            ns, n = struct.unpack(">QI", data[i + 1:i + 13])
            if i + 13 + n > len(data):
                break
            self.take(data[i:i + 1], ns, data[i + 13:i + 13 + n], each)
            i += 13 + n
        self.at += i
        return self.screen

    def still(self):
        return [re.sub("[⢣⡱⡜⢎]", "●", line) for line in self.screen.lines()]

    def take(self, kind, ns, data, each):
        screen = self.screen
        if kind == b"r":
            screen.size(*struct.unpack("HHHH", data))
            self.changed = ns  # Everything is drawn again in a moment. A tap before that would go to a half-drawn screen.
        elif kind == b"i":
            # What the terminal answered to the questions about its colors.
            for code, *rgb in re.findall(rb"\x1b\](1[01]);rgb:(\w+)/(\w+)/(\w+)", data):
                color = "#" + "".join(f"{int(v[:2].ljust(2, b'0'), 16):02x}" for v in rgb)
                setattr(screen, "fg" if code == b"10" else "bg", color)
        elif kind == b"x":
            self.over = int(data)
        elif kind == b"o":
            before = self.still()
            self.held += data
            try:
                text, self.held = self.held.decode(), b""
            except UnicodeDecodeError as e:
                text, self.held = self.held[:e.start].decode(), self.held[e.start:]
            ended = screen.feed(text)
            if self.still() != before:
                self.changed = ns
            if ended and each:
                each(ns, screen)
