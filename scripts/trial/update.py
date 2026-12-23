# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""A person who has Vapor 0.7.85 and updates it, in a home of the trial.

    me = Person(home)                              0.7.85 from its public release, run by the system, with Rex and three logins
    writer = me.session("writer", "Write the text")
    me.update()                                    the installer, then `vapor`
    me.go_back()                                   the commands of the way back
    me.has(writer)                                 in the same process, listed once, with one lease

The installer is the real `scripts/install.sh`. `curl.py` gives it both releases, and `service.py` stands in for launchd or systemd."""
import ctypes, http.client, json, os, re, socket, sys
from pathlib import Path

import old
from home import MAC, Miss, until

HERE = Path(__file__).resolve().parent
UPDATED = "Vapor was updated. Starting its new service. Your sessions go on."


def program(pid):
    """The version of Vapor that this process runs, or None when it's gone."""
    try:
        if MAC:
            path = ctypes.create_string_buffer(4096)
            ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath(pid, path, 4096)
            path = path.value.decode()
        else:
            path = os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return None
    found = re.search(r"/versions/([\d.]+)", path)
    return found and found[1]


class Session:
    """One client that a person started in a tab, and what stays the same as long as it goes on."""

    def __init__(self, name, tab, client):
        self.name, self.tab, self.id, self.pid = name, tab, client["session"], client["pid"]
        self.wrapper = int(self.id.split("-")[1])


class Person:
    def __init__(self, home, clients=("claude", "codex", "agy")):
        self.home, self.old, self.screens = home, old.VERSION, 0
        del home.env["VAPOR_DISABLE_UPDATES"]  # `curl.py` answers instead.
        # The programs under test become a release. Until the update, only Rex is there.
        programs, web = home.x / "programs", home.x / "web"
        programs.mkdir()
        for file in list(home.bin.iterdir()):
            if file.name != "rex":
                file.rename(programs / file.name)
        old.fetch(web, Path(os.environ.get("VAPOR_TRIAL_CACHE") or home.x / "cache"))
        self.new = old.pack(web, programs)
        check = web / "vapor.town/api/update/check"
        check.parent.mkdir(parents=True)
        latest = {"version": self.old, "tag": f"v{self.old}", "manifestUrl": f"https://{old.PAGE}/v{self.old}/vapor-release.json", "critical": False}
        check.write_text(json.dumps({"product": "vapor", "channel": "stable", "latest": latest, "rolloutPercent": 100, "blocked": []}))
        for name in ("launchctl", "systemctl", "curl", "gh"):
            file = home.bin / name
            stand_in = f"{HERE}/service.py {name}" if name.endswith("ctl") else f"{HERE}/{name}.py"
            file.write_text(f'#!/bin/sh\nexec {sys.executable} -I {stand_in} "$@"\n')
            file.chmod(0o755)

        for file in (".zprofile", ".bash_profile"):  # A tab gets a login shell's variables: on macOS, /bin before ~/.local/bin.
            (home.root / file).write_text('export PATH="$HOME/.local/bin:$PATH"\nunset XDG_CONFIG_HOME\n')
        self.install(self.old)
        home.start_rex()
        look = home.screen("look", command=("sh", "-c", 'echo "PATH=$PATH config=$XDG_CONFIG_HOME run=$XDG_RUNTIME_DIR shell=$SHELL"; sleep 2'))
        look.sees("shell=")
        home.say(look.text())
        home.start("service", sys.executable, "-I", HERE / "service.py", "run")
        until((home.x / "service.sock").is_socket, "the stand-in for the system's service manager doesn't start")
        home.vapor("daemon", "install", "--listen", f"127.0.0.1:{home.port}")
        self.runs(self.old)
        for client in clients:
            home.login(client)
        home.vapor("harness", "import")
        self.act_old("/v1/history/auto-summaries", action="off")  # Its command wants port 7845.

    # What the daemon says

    def ask(self, method, path, body=None, read=lambda answer: json.loads(answer.read() or "null")):
        """One request to the daemon, as a program of this person's. Returns what it says, or fails with it."""
        line = http.client.HTTPConnection("localhost", timeout=20)  # 0.7.85 answers no other name.
        line.sock = socket.socket(socket.AF_UNIX)
        line.sock.settimeout(20)
        try:
            line.sock.connect(f"{self.home.x}/d.sock")
            token = (self.home.root / ".local/share/vapor/local-token").read_text().strip()
            line.request(method, path, body and json.dumps(body), {"Content-Type": "application/json", "Authorization": f"Bearer {token}"})
            answer = line.getresponse()
            if answer.status != 200:
                raise Miss(f"{path} says {answer.status}: {answer.read(300).decode(errors='replace')}")
            return read(answer)
        finally:
            line.close()

    def get(self, path):
        return self.ask("GET", path)

    def act_old(self, path, **what):
        """A change that 0.7.85 offers only on its own screen, or only on port 7845."""
        return self.ask("POST", path, what)

    def feed(self):
        """Everything that the new screen knows: the first line of its feed."""
        return self.ask("GET", "/v1/home/feed?format=1", read=lambda answer: json.loads(answer.readline()))["all"]

    def version(self):
        try:
            return self.get("/v2/meta")["version"]
        except (OSError, http.client.HTTPException):
            return None  # Nobody answers.

    def runs(self, version, within=40):
        """The daemon has this version, and `vapor daemon status` says so."""
        until(lambda: self.version() == version, lambda: f"the daemon is {self.version()} and not {version}. Its log: {self.home.log('vapord')}", within)
        said = self.home.vapor("daemon", "status")
        if f"ok (vapord {version})" not in said:
            raise Miss(f"`vapor daemon status` says {said}")

    # What the person does

    def install(self, version):
        """The installer, as the page tells people to run it."""
        done = self.home.run("sh", HERE.parent / "install.sh", VAPOR_VERSION=f"v{version}", VAPOR_TARGET=old.TARGET)
        if done.returncode or f"Installed Vapor {version}" not in done.stdout + done.stderr:
            raise Miss(f"the installer ended with {done.returncode}: {(done.stderr or done.stdout)[-400:]}")
        said = self.home.vapor("--version").split()
        if said[:2] != ["vapor", version]:
            raise Miss(f"after the installer, `vapor --version` says {said}")

    def open(self):
        """Types `vapor` in a tab, and waits for the screen."""
        self.screens += 1
        screen = self.home.screen(f"screen-{self.screens}", command=("vapor",))
        screen.sees("Describe the work", within=60)
        return screen

    def update(self):
        """Installs the new version while everything runs, and types `vapor`. Returns the new screen."""
        self.install(self.new)
        if self.version() != self.old:
            raise Miss(f"right after the installer the daemon is {self.version()}")
        screen = self.open()
        if UPDATED.encode() not in screen.tape.path.read_bytes():
            raise Miss(f"`vapor` started the new service without saying so: {screen.tape.path.read_bytes()[:300]}")
        self.runs(self.new)
        return screen

    def go_back(self):
        self.home.vapor("update", "--rollback")
        self.home.vapor("daemon", "restart", "--force")
        self.runs(self.old)

    def session(self, name, prompt, client="claude", *flags):
        """Starts a client in a tab of its own, and types a prompt."""
        before = {c["pid"] for c in self.home.clients()}
        tab = self.home.screen(name, command=("vapor", client, *flags))

        def new():  # The daemon starts clients, too, to read their usage. Those have no session.
            return next((c for c in self.home.clients() if c["pid"] not in before and c["client"] == client and c["session"]), None)
        started = until(new, lambda: f"{name} doesn't start: {tab.text()[-300:]}", 40)
        tab.type(prompt)
        tab.key("enter")
        until(lambda: any(call["pid"] == started["pid"] and prompt in call["prompt"] for call in self.home.calls("prompt")), f"{name} didn't get its prompt")
        return Session(name, tab, started)

    # What has to stay true

    def client(self, session):
        return next((c for c in self.home.clients() if c["session"] == session.id), None)

    def has(self, *sessions, within=30):
        """Each of these sessions goes on in its own process, stands in the list once, and holds one login."""
        def wrong():
            tasks, leases = self.get("/v1/tasks"), self.get("/v1/snapshot")["leases"]
            for s in sessions:
                client = self.client(s)
                listed = [t["state"] for t in tasks if s.id in (t.get("session_id"), t["id"].removeprefix("session-"))]
                held = [lease for lease in leases if lease["session_id"] == s.id]
                if not client or client["pid"] != s.pid or len(listed) != 1 or len(held) != 1:
                    return (f"{s.name}: its client {'goes on' if client and client['pid'] == s.pid else 'is another process' if client else 'is gone'}, "
                            f"the list has it as {listed}, and it holds {len(held)} logins")
        until(lambda: not wrong(), wrong, within)

    def moved(self, *sessions, within=150):
        """These sessions run the new program in their old process. They look for one every minute, when they are idle."""
        until(lambda: all(program(s.wrapper) == self.new for s in sessions),
              lambda: f"still in the old program: {[s.name for s in sessions if program(s.wrapper) != self.new]}", within)

    def over(self, *sessions):
        """These sessions end by themselves, and hold no login any more."""
        for s in sessions:
            self.home.tell(s.id, "steps", steps=[["end"]])
        ids = {s.id for s in sessions}

        def left():
            return [lease["session_id"] for lease in self.get("/v1/snapshot")["leases"] if lease["session_id"] in ids]
        until(lambda: not left() and not any(self.client(s) for s in sessions), lambda: f"not over: {left()}", 30)
