# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""A person who has Vapor 0.7.85, or a later release, and updates it, in a home of the trial.

    me = Person(home)                              0.7.85 from its public release, run by the system, with Rex and three logins
    writer = me.session("writer", "Write the text")
    me.update()                                    the installer, then `vapor`
    me.go_back()                                   the commands of the way back
    me.starts_over(writer)                         or the service goes back by itself, and stays the same process
    me.has(writer)                                 in the same process, listed once, with one lease

The installer is the real `scripts/install.sh`. `curl.py` gives it both releases, and `service.py` stands in for launchd or systemd."""
import ctypes, http.client, json, os, plistlib, re, socket, subprocess, sys, time
from pathlib import Path

import old
from home import MAC, Miss, Skip, comes, until

HERE = Path(__file__).resolve().parent
INSTALLER = HERE.parent / "install.sh"
UPDATED = "Vapor was updated. Starting its new service. Your sessions go on."
# What the programs under test answer. Each release answers only the format of its own screen.
FORMAT = int(re.search(r"\bFORMAT: u32 = (\d+);", (HERE.parents[1] / "crates/vapor-proto/src/home.rs").read_text())[1])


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
        # A mission's session has no process number in its ID.
        self.wrapper = int(self.id.split("-")[1] if self.id.startswith("vapor-") else subprocess.check_output(["ps", "-o", "ppid=", "-p", str(self.pid)]))


class Person:
    def __init__(self, home, clients=("claude", "codex", "agy"), system=False, moves=False, since="0.7.85", **used):
        """`used` is what these logins have used, as `home.login` takes it. `since` is the release that the person has. With `moves`, the journey waits until sessions
        or the service change to another release by themselves. Whoever builds the programs as a release holds them, without debug assertions and staged by
        `scripts/stage-runtime.sh`, sets VAPOR_TRIAL_ASSERTIONS to `off`."""
        if os.environ.get("VAPOR_TRIAL_ASSERTIONS") != "off":
            if not old.one_program(home.bin):
                raise Skip("an update needs one program under the names vapor and vapord, as a release holds it, and these are two")
            if moves:
                raise Skip("these programs were built with debug assertions, and then nothing moves into another release by itself")
        self.home, self.old, self.target, self.system, self.screens = home, since, old.TARGET, system, 0
        del home.env["VAPOR_DISABLE_UPDATES"]  # `curl.py` answers instead.
        if [int(n) for n in since.split(".")] < [0, 8, 3]:  # Such a session takes Claude Code's suggestion for the person's draft, and stays.
            home.env["CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"] = "false"
        if since.startswith("0.7."):
            home.set("folds", False)  # It never sends a text that its client draws as a label, and here its program goes on until its session moves.
        # The programs under test become a release. Until the update, only Rex is there.
        programs, web = home.x / "programs", home.x / "web"
        programs.mkdir()
        for file in list(home.bin.iterdir()):
            if file.name != "rex":
                file.rename(programs / file.name)
        self.new = old.pack(web, programs)
        if [int(n) for n in re.findall(r"\d+", self.new)] <= [int(n) for n in since.split(".")]:
            raise Skip(f"these programs are {self.new}, and nobody updates to them from {since}")
        old.fetch(web, Path(os.environ.get("VAPOR_TRIAL_CACHE") or home.x / "cache"), since)
        check = web / "vapor.town/api/update/check"
        check.parent.mkdir(parents=True)
        latest = {"version": self.old, "tag": f"v{self.old}", "manifestUrl": f"https://{old.PAGE}/v{self.old}/vapor-release.json", "critical": False}
        check.write_text(json.dumps({"product": "vapor", "channel": "stable", "latest": latest, "rolloutPercent": 100, "blocked": []}))
        for name in ("curl", "gh") if system else ("curl", "gh", "launchctl", "systemctl"):
            file = home.bin / name
            stand_in = f"{HERE}/service.py {name}" if name.endswith("ctl") else f"{HERE}/{name}.py"
            file.write_text(f'#!/bin/sh\nexec {sys.executable} -I {stand_in} "$@"\n')
            file.chmod(0o755)

        for file in (".zprofile", ".bash_profile"):  # A tab gets a login shell's variables: on macOS, /bin before ~/.local/bin.
            (home.root / file).write_text('export PATH="$HOME/.local/bin:$PATH"\nunset XDG_CONFIG_HOME\n')
        self.install(self.old)
        if system:
            self.use_system()
        home.start_rex()
        if not system:
            home.start("service", sys.executable, "-I", HERE / "service.py", "run")
            until((home.x / "service.sock").is_socket, "the stand-in for the system's service manager doesn't start")
            home.vapor("daemon", "install", "--listen", f"127.0.0.1:{home.port}")
        self.runs(self.old)
        for client in clients:
            home.login(client, **used)
        home.vapor("harness", "import")
        if since == "0.7.85":
            self.act_old("/v1/history/auto-summaries", action="off")  # Its command wants port 7845.
        else:
            home.act(do="set", to={"summarize-sessions": False}, confirm=True)

    def use_system(self):
        """The machine's own launchd or systemd runs the service, on the port that everybody uses. It is told where this home is."""
        home, theirs = self.home, Path.home()
        if not os.environ.get("GITHUB_ACTIONS") or (theirs / ".config/vapor").exists():
            raise Miss("only a new machine of GitHub's may run this")
        del home.env["VAPOR_DAEMON_URL"]
        ours = {name: home.env[name] for name in ("HOME", "REX_AUTOSTART", "DO_NOT_TRACK", "VAPOR_BROWSER_URL")}
        if MAC:
            home.vapor("daemon", "install")
            home.vapor("daemon", "stop")
            file = home.root / "Library/LaunchAgents/town.vapor.vapord.plist"
            service = plistlib.loads(file.read_bytes())
            service["EnvironmentVariables"] = {**service.get("EnvironmentVariables", {}), **ours}
            file.write_bytes(plistlib.dumps(service))
            home.vapor("daemon", "start")
            return
        home.run("sudo", "-n", "loginctl", "enable-linger", home.env["USER"])
        run, real = home.root / "run", Path(f"/run/user/{os.getuid()}")
        until((real / "systemd/private").is_socket, "this machine has no systemd for its user")
        (run / "systemd").symlink_to(real / "systemd")
        (real / "rex").symlink_to(run / "rex")
        more = theirs / ".config/systemd/user/vapord.service.d/trial.conf"
        more.parent.mkdir(parents=True)
        more.write_text("[Service]\n" + "".join(f'Environment="{name}={value}"\n' for name, value in ours.items()))
        (home.root / ".config").mkdir(exist_ok=True)
        (home.root / ".config/systemd").symlink_to(theirs / ".config/systemd")
        home.vapor("daemon", "install")

    def forecasts(self):
        """0.7.85 asks Vapor Trail whether work fits into what a login has left, and Trail knows that from the past. Made-up people have
        none, so its answers become a yes. What it really said is kept with the logs."""
        trail = next(Path(os.path.realpath(self.home.bin / "vapord")).parent.glob("vapor-trail-*"))
        real, said = trail.rename(self.home.x / "trail"), self.home.x / "logs/forecasts.jsonl"
        trail.write_text(f"""#!/bin/sh
[ "$1" = forecast ] || exec {real} "$@"
{real} "$@" | tee -a {said} | {sys.executable} -I -c '
import json, sys
answer = json.load(sys.stdin)
answer.update(has_reference_price=True, fit="yes", conflicting_observations=0)
for bucket in answer["buckets"]:
    bucket.update(fit="yes", reset_before_exhaustion_at_recent_pace=True)
print(json.dumps(answer))'
""")
        trail.chmod(0o755)

    # What the daemon says

    def ask(self, method, path, body=None, read=lambda answer: json.loads(answer.read() or "null")):
        """One request to the daemon, as a program of this person's. Returns what it says, or fails with it."""
        line = http.client.HTTPConnection("localhost", 7845, timeout=20)  # 0.7.85 answers no other name.
        try:
            if not self.system:
                line.sock = socket.socket(socket.AF_UNIX)
                line.sock.settimeout(20)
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
        """Everything that the new screen knows: the first line of its feed. Each version answers only its own format."""
        # The installed release and the candidate can expect different formats.
        released = {f"0.8.{n}": n + 1 for n in range(6)}
        released.update({f"0.8.{n}": 7 for n in range(6, 14)})
        released["0.8.20"] = 14
        released["0.8.28"] = 19
        version = self.version()
        number = FORMAT if version == self.new else released.get(version, FORMAT)
        return self.ask("GET", f"/v1/home/feed?format={number}", read=lambda answer: json.loads(answer.readline()))["all"]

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
        done = self.home.run("sh", INSTALLER, VAPOR_VERSION=f"v{version}", VAPOR_TARGET=self.target)
        if done.returncode or f"Installed Vapor {version}" not in done.stdout + done.stderr:
            raise Miss(f"the installer ended with {done.returncode}: {(done.stderr or done.stdout)[-400:]}")
        said = self.home.vapor("--version").split()
        if said[:2] != ["vapor", version]:
            raise Miss(f"after the installer, `vapor --version` says {said}")

    def open(self):
        """Types `vapor` in a tab, which brings Vapor's own tab to the front. Returns one more of that screen, which the trial can read and tap."""
        self.screens += 1
        self.typed = self.home.screen(f"typed-{self.screens}", command=("vapor",))
        self.home.front("Describe the work", within=60, vapor=True)
        screen = self.home.screen(f"screen-{self.screens}")
        screen.sees("Describe the work", within=60)  # Vapor itself waits that long for the new service.
        # The prompt comes first, and the rest a moment later.
        until(lambda: any(words in screen.text() for words in ("Keep these", "USAGE")), "the screen has only the prompt", 40)
        if "Keep these" in screen.text():  # What Vapor does by itself, listed once, with the person's own values.
            screen.picture("list")
            time.sleep(0.6)  # A new row takes no Enter for 400 ms.
            screen.key("enter")
            if not comes(lambda: "Keep these" not in screen.text(), 3):
                # On a machine that stands nearly still, those 400 ms last longer. A person presses again.
                self.home.say("Enter didn't count at first, so it is pressed once more")
                screen.key("enter")
            screen.misses("Keep these")
        if comes(lambda: "Add the key" in screen.text(), 2):
            time.sleep(0.6)  # A new row takes no tap for 400 ms.
            # A session above it may have “No usage left”.
            rows = [line for line in screen.rows() if "No" in line]
            screen.tap("No", row=next(row for row, line in enumerate(rows) if "Add the key" in line))
            screen.misses("Add the key")
        return screen

    def update(self):
        """Installs the new version while everything runs, and types `vapor`. Returns the new screen."""
        self.install(self.new)
        # From 0.8.0 on the service finds the new program by itself within a minute, and then `vapor` has nothing to say.
        waits = self.old.startswith("0.7.")
        if waits and self.version() != self.old:
            raise Miss(f"right after the installer the daemon is {self.version()}")
        screen = self.open()
        # When the old service answers slowly, the screen opens in this tab and covers the line. Only the recording still has it then.
        if waits and UPDATED.encode() not in open(self.typed.tape.path, "rb").read():
            raise Miss(f"`vapor` started the new service and said: {self.typed.text()[:300]}")
        self.runs(self.new)
        return screen

    def go_back(self):
        self.home.vapor("update", "--rollback")
        self.home.vapor("daemon", "restart", "--force")
        self.runs(self.old)

    def service(self):
        """The process of the service, as the system knows it."""
        if MAC:
            said = self.home.run("launchctl", "print", f"gui/{os.getuid()}/town.vapor.vapord").stdout
        else:
            said = self.home.run("systemctl", "--user", "show", "vapord.service", "--property=MainPID").stdout
        found = re.search(r"^(?:\tpid = |MainPID=)(\d+)$", said, re.MULTILINE)
        return found and int(found[1])

    def starts_over(self, *sessions):
        """The service starts in its own process: on a Mac when `vapor` asks for a restart, and everywhere when another release is installed.
        launchd refuses the first start of each release, and tries again only ten seconds later. Nobody asks it for one."""
        home, first = self.home, self.service()
        home.vapor("daemon", "restart")
        self.runs(self.new)
        now = self.service()
        home.check(first and now and (now == first) == MAC, f"before `vapor daemon restart` the service was process {first}, and now it is {now}")
        home.vapor("update", "--rollback")
        last = time.monotonic()

        def back():
            nonlocal last
            version = self.version()
            if version == self.new:
                last = time.monotonic()
            return version == self.old
        until(back, "the service doesn't start the release that is installed", 90)
        home.say(f"nobody answered for {time.monotonic() - last:.1f} s")
        after = self.service()
        home.check(after == now, f"the service was process {now} in the new release, and in the earlier one it is {after}")
        self.runs(self.old)
        self.has(*sessions)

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

    def all_well(self):
        """At the end of a journey: no program of Vapor broke down, and none asked the web for something that the trial doesn't know."""
        logs = self.home.x / "logs"
        for file in logs.glob("vapord*.log"):
            text = file.read_text(errors="replace")
            self.home.check("panicked" not in text, f"{file.name}: {' '.join(text[text.find('panicked') - 100:].split())[:400]}")
        calls = [json.loads(line) for line in (logs / "curl.jsonl").read_text().splitlines()] if (logs / "curl.jsonl").exists() else []
        odd = {call["address"].split("?")[0] for call in calls if not call["known"]} - {"http://127.0.0.1:7845/v1/health", "https://models.dev/api.json"}
        self.home.check(not odd, f"somebody asked for {sorted(odd)}")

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
