# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""One made-up person's computer in a new folder under /tmp: Rex, a stand-in for its app, Vapor, and stand-in clients.

    home.login("claude"), home.login("codex")       two clients, signed in as ana@example.com
    home.begin()                                    Rex, a stand-in for its app, and Vapor's daemon
    me = home.screen()                              `vapor home` in a tab, and a person in front of it
    me.type("Fix the flaky test"), me.key("enter")
    me.sees("1 working")                            waits for words, and fails when they don't come
    me.tap("Allow once")                            points at words and clicks
    me.picture("answered")                          keeps the screen as SVG and as text

`home.plan` says what the clients do with a prompt, and `home.tell` steers them while they run. `client.py` lists the steps."""
import contextlib, http.client, itertools, json, math, os, platform, re, shutil, signal, socket, sqlite3, subprocess, sys, time, uuid
from pathlib import Path

from rex import App
from terminal import Recording

HERE = Path(__file__).resolve().parent
MAC = platform.system() == "Darwin"
TMP = Path("/tmp").resolve()
PREFIX = "vapor-trial-"
FOLDERS = {"claude": ".claude", "codex": ".codex", "agy": ".gemini/antigravity-cli", "grok": ".grok"}


class Miss(Exception):
    """What a journey saw instead of what SPEC.md promises."""


class Skip(Exception):
    """Why these programs can't take a journey."""


def last_screens(folder, out):
    """The last picture of every screen in this folder. A screen that ends leaves nothing, so the first call counts."""
    for tape in folder.glob("*.tap"):
        if not (out / f"last-{tape.stem}.txt").exists():
            screen = Recording(tape).read()
            (out / f"last-{tape.stem}.svg").write_text(screen.svg())
            (out / f"last-{tape.stem}.txt").write_text(screen.text())


def alive(pid):
    try:
        os.kill(int(pid), 0)
        return True
    except OSError:
        return False


def until(true, what, within=15):
    """Waits for a value that isn't empty, and returns it."""
    end = time.monotonic() + within
    while True:
        got = true()
        if got:
            return got
        if time.monotonic() > end:
            raise Miss(f"{what()if callable(what) else what} (waited {within} s)")
        time.sleep(0.02)


def comes(true, within):
    """Waits like `until`, for something that may stay away."""
    try:
        return until(true, "", within)
    except Miss:
        return None


def choice(args):
    """The model and the effort that a client was started with."""
    given = dict(zip(args, args[1:]))
    model = next((given[name] for name in ("--model", "-m") if name in given), None)
    effort = given.get("--effort") or next((a.split("=", 1)[1].strip('"') for a in args if a.startswith("model_reasoning_effort=")), None)
    if model and not effort and "gemini" in model:
        model, effort = model.rsplit("-", 1)
    return model, effort


PORTS = itertools.count(int(os.environ.get("VAPOR_TRIAL_PORT") or 20_000 + os.getpid() * 4 % 12_000))


def free_port():
    """A port for a server of this home. The system gives higher ones to calls that go out, and one of those could take the port while
    its server starts again."""
    for port in PORTS:
        with contextlib.suppress(OSError), socket.create_server(("127.0.0.1", port)):
            return port


class Home:
    def __init__(self, root, programs, out):
        # Nobody's own home may ever be used here, so only a new and empty folder will do.
        self.root, self.out = Path(root), Path(out)
        if self.root.parent != TMP or not self.root.name.startswith(PREFIX) or os.listdir(self.root):
            raise SystemExit(f"{root} isn't a new folder {TMP}/{PREFIX}…")
        self.x, self.bin = self.root / ".trial", self.root / ".local/bin"
        for folder in (self.x / "logs", self.x / "c", self.root / "tmp", self.root / "run", self.root / "work", self.bin, self.out):
            folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.programs(programs)
        # A login shell can reset PATH as well as the folder with settings.
        for profile in (".profile", ".zprofile"):
            (self.root / profile).write_text('export XDG_CONFIG_HOME="$HOME/.config"\nexport PATH="$HOME/.local/bin:$PATH"\n')
        self.port = free_port()
        self.env = {
            "HOME": str(self.root), "USER": os.environ.get("USER", "ana"), "LOGNAME": os.environ.get("USER", "ana"),
            "SHELL": "/bin/zsh" if MAC else "/bin/bash", "LANG": "en_US.UTF-8" if MAC else "C.UTF-8", "TERM": "xterm-256color",
            "TMPDIR": str(self.root / "tmp"), "PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin",
            "VAPOR_DAEMON_URL": f"unix://{self.x}/d.sock", "REX_AUTOSTART": "0", **({} if MAC else {"XDG_RUNTIME_DIR": str(self.root / "run")}),
            # Nothing here may call out, or reach a browser that belongs to a person. Nobody listens on port 9.
            "DO_NOT_TRACK": "1", "VAPOR_DISABLE_UPDATES": "1", "VAPOR_BROWSER_URL": "http://127.0.0.1:9"}
        self.running, self.screens, self.app, self.window = {}, [], None, (99, 60)
        self.pictures, self.began = 0, time.monotonic()

    def say(self, *words):
        """One line of the journey's own log. The last one also tells where a journey got stuck."""
        print(f"{time.monotonic() - self.began:6.1f} s  ", *words, flush=True)

    def check(self, true, wrong, finding=None):
        """Fails with these words unless it is true. A finding that is still open only gets a line, and another line once it is fixed."""
        if finding:
            self.say(f"finding {finding} {'is fixed' if true else 'is still open: ' + wrong}")
        elif not true:
            raise Miss(wrong)

    def picture(self, name, text):
        """Keeps a text beside the pictures of the screen, such as a pane of a session."""
        self.pictures += 1
        (self.out / f"{self.pictures:02}-{name}.txt").write_text(text)

    def programs(self, folder):
        """Puts these programs on the PATH, in place of older ones with the same names. The folder must lie under /tmp, too."""
        for program in Path(folder).iterdir():
            (self.bin / program.name).unlink(missing_ok=True)
            os.link(program, self.bin / program.name)  # macOS checks each new program for a second, but not a link to an old one

    def keep(self):
        """After a failure: the text of every pane in Rex, and what Vapor's own list says."""
        last_screens(self.x, self.out)
        try:
            for group, _, tabs in self.app.tree():
                for _, tab, panes in tabs:
                    for block, label in panes:
                        text = self.app.text({"session_id": group, "block_id": block})
                        (self.out / f"last-pane-{re.sub(r'[^A-Za-z0-9]+', '-', label or tab)[:40]}-{block[-4:]}.txt").write_text(text)
            (self.out / "last-sessions.txt").write_text(self.run("vapor", "sessions").stdout)
            with sqlite3.connect(self.root / ".local/share/vapor/vapor.db") as store:
                rows = store.execute("SELECT record_json, facets_json FROM core_tasks").fetchall()
            (self.out / "last-records.txt").write_text("\n\n".join(f"{record}\n{facets}" for record, facets in rows))
            asked = (self.ask(f"/v1/tasks/{json.loads(record)['id']}/approvals") for record, _ in rows)
            (self.out / "last-requests.txt").write_text("\n".join(asked))
            logins = json.loads(self.ask("/v1/snapshot"))["accounts"]
            (self.out / "last-logins.txt").write_text(json.dumps(logins, indent=1))
            files = (str(f.relative_to(self.root)) for f in self.root.rglob("*") if f.is_file() and "/work/" not in str(f))
            (self.out / "last-files.txt").write_text("\n".join(sorted(files)))
        except Exception as e:
            print(f"The panes aren't kept: {e}", flush=True)

    # Clients and their logins

    def subscription_order(self, *clients):
        """Give a new profile the same private config file as Settings."""
        path = self.root / ".config/vapor/config.toml"
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        path.touch(mode=0o600, exist_ok=False)
        path.write_text(f"[defaults]\norder = {json.dumps(clients)}\n")

    def install(self, client):
        """Puts a stand-in for a client on the PATH."""
        file = self.bin / client
        file.write_text(f'#!/bin/sh\nexec {sys.executable} -I {HERE}/client.py {client} "$@"\n')
        file.chmod(0o755)

    def login(self, client, email="ana@example.com", folder=None, trusts=None, **more):
        """Signs somebody in to a client, which is installed if it wasn't. `five` and `week` are what they used in percent,
        `five_resets` and `week_resets` the hours until the resets, and `models` which release a name of Claude's stands for.
        Claude asks whether it may trust a folder only when `trusts` names the ones that it does."""
        if not (self.bin / client).exists():
            self.install(client)
        folder = self.root / (folder or FOLDERS[client])
        folder.mkdir(parents=True, exist_ok=True)
        self.meter(folder, **{"signed_in": True, "email": email, "five": 18, "week": 41, "five_resets": 2.5, "week_resets": 83,
                             "asks_trust": trusts is not None, **more})
        if client == "claude":
            file = self.root / ".claude.json" if folder.name == ".claude" else folder / ".claude.json"
            projects = {os.path.realpath(self.root / f): {"hasTrustDialogAccepted": True} for f in trusts or []}
            file.write_text(json.dumps({"oauthAccount": {"emailAddress": email, "accountUuid": f"trial-{email}"}, "projects": projects}))
            if self.get("title", None):
                (folder / "settings.json").write_text('{"tui": "default"}')
        elif client == "codex":
            (folder / "auth.json").write_text("{}")
        return folder

    def meter(self, folder, **more):
        """Changes what a login's client says from now on about who is signed in and what is used.
        A reset comes with a full minute, because the clients name no seconds."""
        file = self.root / FOLDERS.get(folder, folder) / "trial.json" if isinstance(folder, str) else folder / "trial.json"
        old = json.loads(file.read_text()) if file.exists() else {}
        for name in ("five_resets", "week_resets"):
            if name in more:
                more[name] = math.ceil((time.time() + more[name] * 3600) / 60) * 60
        file.write_text(json.dumps({**old, **more}))

    def plan(self, **steps):
        """What the clients do with a prompt that contains these words. See `client.py`."""
        self.set("plan", {**self.get("plan", {}), **steps})

    def set(self, name, value):
        new = self.x / f"{name}.new"
        new.write_text(json.dumps(value))
        new.rename(self.x / f"{name}.json")

    def get(self, name, other):
        file = self.x / f"{name}.json"
        return json.loads(file.read_text()) if file.exists() else other

    def clients(self):
        """The stand-in client of every session: its state, its request, its last words."""
        out = []
        for door in sorted((self.x / "c").iterdir()):
            try:
                out.append(ask(door, {"do": "look"}))
            except (OSError, ValueError):
                pass  # it ended meanwhile
        # Vapor also starts clients in a terminal that nobody sees, to read what a login has left.
        return [c for c in out if c["session"]]

    def client(self, words, within=15):
        """The one client whose prompt, ID, or last words contain these words. A number is its process: an ID can hold the same digits."""
        def found():
            hits = [c for c in self.clients() if (words == c["pid"] if isinstance(words, int) else
                                                  words in json.dumps([c["id"], c["session"], c["first"], c["said"]], ensure_ascii=False))]
            return hits[0] if len(hits) == 1 else None
        return until(found, f"no client works on “{words}”", within)

    def tell(self, words, do, **more):
        """Steers a client while it runs: steps=[…], menu with command=…, type with text=…, key with key=…."""
        return ask(self.x / "c" / str(self.client(words)["pid"]), {"do": do, **more})

    def calls(self, what=None):
        """What the stand-in clients wrote down: each start, prompt, key, answer, and end."""
        file = self.x / "logs/calls.jsonl"
        rows = [json.loads(line) for line in file.read_text().split("\n")[:-1]] if file.exists() else []  # The last one may be half written.
        return [r for r in rows if what in (None, r["is"])]

    def approvals(self, mode):
        """`off` leaves every permission request to the person. Vapor reads it when it starts."""
        file = self.root / ".config/vapor/approvals.json"
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(json.dumps({"mode": mode}))

    # Programs

    def start(self, name, *argv, **env):
        log = open(self.x / f"logs/{name}.log", "ab")
        self.running[name] = subprocess.Popen(argv, executable=shutil.which(argv[0], path=self.env["PATH"]), env={**self.env, **env}, cwd=self.root,
                                              stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        self.say("starts", name)

    def stop(self, name, wait=10):
        """Ends a program as the system does. Returns the seconds that it took."""
        program, began = self.running.pop(name), time.monotonic()
        program.terminate()
        try:
            program.wait(wait)
        except subprocess.TimeoutExpired:
            self.say(name, "didn't end by itself")
        signal_group(program.pid, signal.SIGKILL)
        program.wait()
        self.say("ends", name)
        return time.monotonic() - began

    def run(self, *argv, text="", timeout=60, folder=None, **env):
        """Runs one command of this home, and returns how it ended with what it printed."""
        self.say("runs", *argv)
        return subprocess.run(argv, executable=shutil.which(argv[0], path=self.env["PATH"]), env={**self.env, **env}, cwd=folder or self.root / "work",
                              input=text, capture_output=True, text=True, timeout=timeout)

    def vapor(self, *args, **more):
        """Runs a command of Vapor that has to work, and returns what it printed."""
        done = self.run("vapor", *args, **more)
        if done.returncode:
            raise Miss(f"`vapor {' '.join(args)}` ended with {done.returncode}: {(done.stderr or done.stdout).strip()[-300:]}")
        return done.stdout

    def start_rex(self):
        self.start("rex", "rex", "server", "run")
        door = self.root / ("Library/Application Support/rex" if MAC else "run/rex") / "server.sock"

        def connect():
            try:
                return App(str(door), *self.window)
            except (ConnectionRefusedError, FileNotFoundError):
                return None
        self.app = until(connect, lambda: "Rex didn't start: " + self.log("rex"))

    def start_daemon(self):
        token = self.root / ".local/share/vapor/local-token"
        old = token.read_text() if token.exists() else None  # It listens a moment before it writes the new one.
        self.start("vapord", "vapord", "--listen", f"127.0.0.1:{self.port}", "--socket", f"{self.x}/d.sock", "--state", f"{self.root}/.config/vapor/pool.json")

        def answers():
            with socket.socket(socket.AF_UNIX) as s:
                return s.connect_ex(f"{self.x}/d.sock") == 0 and token.exists() and token.read_text() != old
        until(answers, lambda: "The daemon didn't start: " + self.log("vapord"))

    def free_reset(self, client_folder, login="claude:ana-example", days=8):
        """Gives a Claude login a free reset of its week, and a stand-in for Vapor Browser in which it is signed in. Goes before `begin`."""
        self.meter(client_folder, org=str(uuid.uuid4()), free=int(time.time()) + days * 86400)
        self.browser(client_folder, login)

    def browser(self, client_folder, login="claude:ana-example"):
        """Start a private Vapor Browser stand-in before the daemon."""
        # The words are those that `scripts/runtime-sizes.py` looks for in a release.
        if b"A build for tests opens no password store." in (self.bin / "vapor").read_bytes():
            raise Skip("these programs were built with their tests, and then Vapor opens no browser")
        port = free_port()
        self.env["VAPOR_BROWSER_URL"] = f"http://127.0.0.1:{port}"
        self.start("browser", sys.executable, str(HERE / "browser.py"), str(port), login, str(client_folder))

        def listens():
            with socket.socket() as s:
                return s.connect_ex(("127.0.0.1", port)) == 0
        until(listens, lambda: "the stand-in for Vapor Browser doesn't start: " + self.log("browser"))  # Vapor looks for it only once an hour.

    def begin(self, new=False):
        """Starts everything but the screen. Vapor knows the clients' logins and has the answers to its first questions, unless it is `new`."""
        if not new:
            settings = self.root / ".config/rex/init.lua"
            settings.parent.mkdir(parents=True)
            settings.write_text(self.vapor("rex", "key"))
        self.start_rex()
        self.start_daemon()
        if not new:
            self.vapor("harness", "import")
            self.act(do="set", to={"summarize-sessions": False}, confirm=True)

    def wait_for_logins(self, count):
        """Wait for the first usage reading before starting sessions in a fresh home."""
        def ready():
            accounts = json.loads(self.ask("/v1/snapshot"))["accounts"]
            return len(accounts) == count and all((a.get("usage") or {}).get("observed_at_secs") for a in accounts)

        until(ready, "Vapor hasn't read usage for every test login", 100)

    def ask(self, path, body=None):
        """One request to the daemon. Its answer as text."""
        line = http.client.HTTPConnection("localhost", timeout=20)
        line.sock = socket.socket(socket.AF_UNIX)
        line.sock.connect(f"{self.x}/d.sock")
        token = (self.root / ".local/share/vapor/local-token").read_text().strip()
        line.request("POST" if body else "GET", path, body, {"Content-Type": "application/json", "Authorization": f"Bearer {token}"})
        reply = line.getresponse()
        text = reply.read().decode()
        line.close()
        if reply.status != 200 or '"error"' in text[:9]:
            raise Miss(f"the daemon says {reply.status} {text[:200]} to {body or path}")
        return text

    def act(self, **what):
        """What a screen could send. Good for getting somewhere, not for showing that a screen can."""
        answer = json.loads(self.ask("/v1/home/act", json.dumps(what)))
        if answer["result"] == "refused":
            raise Miss(f"Vapor refuses {what}: {answer['say']}")
        return answer

    def start_session(self, prompt, model, effort="high", folder="work", **more):
        """Starts a session without the prompt line, and returns its ID. `ultra=True` turns Ultra on."""
        self.say("starts a session:", prompt)
        (self.root / folder).mkdir(parents=True, exist_ok=True)
        answer = self.act(do="start", key=uuid.uuid4().hex, prompt=prompt,
                          choice={"target": {"model": model}, "folder": str(self.root / folder), "effort": effort, **more})
        if answer.get("result") != "started":
            raise Miss(f"the start of “{prompt}” says {answer}")
        return answer["id"]

    def screen(self, name="screen", folder="work", command=("vapor", "home")):
        self.screens.append(Screen(self, name, folder, command))
        return self.screens[-1]

    def log(self, name):
        file = self.x / f"logs/{name}.log"
        return " ".join(file.read_text(errors="replace").split())[-400:] if file.exists() else ""

    def front(self, *words, within=20, picture=None, vapor=False, ready=None):
        """Waits until the pane in front of the person shows these words, and returns all of its text. Vapor's own screen
        counts only with `vapor`, because its preview repeats what a session said. `ready` sees the original rows."""
        own = set() if vapor else {screen.tab for screen in self.screens if screen.command in (("vapor",), ("vapor", "home"))}

        def shown():
            frame = self.app.text()
            text = " ".join(frame.split())
            if text and self.app.front_tab() not in own and all(w in text for w in words) and (ready is None or ready(frame)):
                return text, frame
        text, frame = until(shown, lambda: f"no {' and '.join(words)} in the pane in front, but {' '.join(self.app.text().split())[:300]}", within)
        self.say("sees in front", *words)
        if picture:
            self.picture(picture, frame)
        return text

    def none_panicked(self):
        """A thread that panics ends only its own work, so the journey may not have noticed."""
        for file in (self.x / "logs").glob("*.log"):
            text = file.read_text("utf-8", "replace")
            self.check("panicked at" not in text, f"{file.name}: {' '.join(text[text.find('panicked at'):].split())[:400]}")

    def none_killed(self):
        """A Claude that is killed within ten seconds of its start leaves a mark, and draws another screen the next time."""
        for file in self.root.rglob(".claude.json"):
            me = json.loads(file.read_text())
            killed = [pid for pid in me.get("fullscreenBootPending", {}) if not alive(pid)]
            if killed or "fullscreenBootStrikes" in me or "fullscreenAutoDisabled" in me:
                raise Miss(f"a client of Claude was killed right after its start ({file.parent.name}: {', '.join(killed) or 'the next one saw it'})")

    def end(self):
        """Ends everything that began here."""
        for name in reversed(list(self.running)):
            self.stop(name)
        end_all(self.root)


class Screen:
    """One program in a tab of the person's own, and the person in front of it."""

    def __init__(self, home, name, folder, command):
        self.home, self.name, self.command = home, name, command
        self.tape = Recording(home.x / f"{name}.tap")
        self.tab = home.app.open(name, [sys.executable, str(HERE / "tap.py"), str(self.tape.path), *command], home.root / folder)
        self.last = time.monotonic_ns()

    def text(self, cols=None):
        """The words on the screen, or in its first `cols` columns, in one line, with one space between them."""
        return " ".join(re.sub("[─━▕]", " ", " ".join(row[:cols] for row in self.rows())).split())

    def rows(self):
        return self.tape.read().text().splitlines()

    def sees(self, *words, within=20):
        """Waits until all of these words are on the screen at once. Returns the milliseconds since the last key or tap."""
        until(lambda: all(w in self.text() for w in words),
              lambda: "no " + " and no ".join(f"“{w}”" for w in words if w not in self.text()) + f" on the {self.name}", within)
        self.home.say("sees", *words)
        return (self.tape.changed - self.last) / 1e6

    def misses(self, *words, within=20, cols=None):
        """Waits until none of these words is on the screen, or in its first `cols` columns. The preview beside them shows what
        a session did, so an answered command or question stands there rightly."""
        until(lambda: not any(w in self.text(cols) for w in words),
              lambda: "still " + " and ".join(f"“{w}”" for w in words if w in self.text(cols)) + f" on the {self.name}", within)

    def act(self, what):
        """Before each step of a person: this tab is in front, and nothing has moved for a moment, because Vapor ignores
        a key or a tap on a row that came less than 400 ms ago."""
        app = self.home.app
        if app.shown != self.tab[0] or app.front()[0] != self.tab[1]:
            app.show(*self.tab)
        until(self.text, f"the {self.name} stays empty")
        end = time.monotonic() + 2  # A clock on the screen may move for ever.
        while self.tape.read() and time.monotonic_ns() - max(self.last, self.tape.changed) < 450e6 and time.monotonic() < end:
            time.sleep(0.02)
        self.home.say(what)
        self.last = time.monotonic_ns()

    def key(self, *keys):
        """Keys by name, such as `enter` or `ctrl+u`."""
        for key in keys:
            self.act(key)
            *mods, last = key.split("+") if len(key) > 1 else [key]
            self.home.app.key(last, *mods)

    def type(self, words):
        self.act(f"types {words}")
        self.home.app.type(words)

    def paste(self, words):
        self.act(f"pastes {words[:60]}")
        self.home.app.paste(words)

    def place(self, words, row=0, cols=None):
        """The column and the row of the middle of these words, where they stand for the time number `row` in the first `cols` columns.
        The last time is number -1."""
        def look():
            hits = [(line.index(words) + len(words) // 2, y) for y, line in enumerate(self.tape.read().lines()) if words in line[:cols]]
            return hits[row] if hits and len(hits) > row else None
        return until(look, f"no “{words}” to tap on the {self.name}")

    def tap(self, words, row=0, cols=None):
        # It says so for a second after the last request, and then everything below moves up.
        until(lambda: "All clear" not in self.text(), f"“All clear” stays on the {self.name}", 5)
        self.place(words, row, cols)
        self.act(f"taps {words}")
        self.home.app.click(*self.place(words, row, cols))

    def select(self, words, to=None):
        """Drags the pointer from the first letter of these words to their last one, or to the last one of `to`."""
        to = to or words
        self.place(words), self.place(to)
        self.act(f"drags over {words}" if to == words else f"drags from {words} to {to}")
        (x, y), (end, below) = self.place(words), self.place(to)
        self.home.app.drag((x - len(words) // 2, y), (end - len(to) // 2 + len(to) - 1, below))

    def copied(self, words):
        """Waits until these words are what the clipboard got last."""
        copies = self.home.app.copies
        until(lambda: copies[-1:] == [words], lambda: f"the clipboard got {copies[-3:]}, not “{words}”")
        self.home.say("copied", words)

    def size(self, cols, rows, theme=None):
        self.home.app.resize(cols, rows, theme)
        until(lambda: (self.tape.read().cols, self.tape.screen.rows) == (cols, rows), f"the {self.name} didn't get its new size")

    def end(self):
        """The person closes the tab."""
        self.home.app.close(*self.tab)
        until(lambda: self.tape.read() and self.tape.over, f"the {self.name} doesn't end")

    def picture(self, name):
        """Keeps the screen as it is now, as SVG and as text."""
        self.home.pictures += 1
        screen, file = self.tape.read(), self.home.out / f"{self.home.pictures:02}-{name}-{self.tape.screen.cols}x{self.tape.screen.rows}"
        file.with_suffix(".svg").write_text(screen.svg())
        file.with_suffix(".txt").write_text(screen.text())


def ask(door, question):
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(5)
        s.connect(str(door))
        with s.makefile("rwb") as f:
            f.write(json.dumps(question).encode() + b"\n")
            f.flush()
            return json.loads(f.readline())


def signal_group(pid, what):
    try:
        os.killpg(pid, what)
    except (ProcessLookupError, PermissionError):
        pass


def processes(root):
    """What runs in this home, however it was started. A program belongs to it when its folder lies there."""
    found = set()
    if MAC:
        rows = subprocess.run(["lsof", "-a", "-u", str(os.getuid()), "-d", "cwd", "-Fpn"], capture_output=True, text=True, errors="replace").stdout
        pid = 0
        for row in rows.splitlines():
            if row[0] == "p":
                pid = int(row[1:])
            elif row.startswith(f"n{root}"):
                found.add(pid)
        return found
    for link in Path("/proc").glob("[0-9]*/cwd"):
        try:
            if os.readlink(link).startswith(str(root)):
                found.add(int(link.parent.name))
        except OSError:
            pass  # it ended meanwhile, or belongs to somebody else
    return found


def end_all(root):
    """Ends what still runs in this home."""
    for what in (signal.SIGTERM, signal.SIGKILL):
        left, end = processes(root), time.monotonic() + 5
        for pid in left:
            try:
                os.kill(pid, what)
            except ProcessLookupError:
                pass
        while left and time.monotonic() < end:
            time.sleep(0.1)
            left = processes(root)
