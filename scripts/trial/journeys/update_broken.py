# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The update from 0.7.85 when something goes wrong: the installer or the new service is killed, another program locks the
database, the disk is full, or an old mission can't be read. Nothing is lost, and the next try works."""
import contextlib, json, os, shutil, signal, sqlite3, subprocess, sys, time

from home import MAC, Miss, comes, signal_group, until
from journeys import journey
from journeys.update import came_over, now_missions, old_missions
from update import INSTALLER, Person

# From the plan for the day of the update: the copy before it, and the way to put it back.
COPY = """(umask 077; S="$HOME/vapor-before-0.8.0"; D="$HOME/.local/share/vapor"; C="$HOME/.config/vapor"; mkdir "$S" &&
/usr/bin/sqlite3 "$D/vapor.db" "PRAGMA query_only=1" "BEGIN" "SELECT count(*) FROM sqlite_schema" ".backup '$S/vapor.db'" &&
/usr/bin/sqlite3 "$D/prompt-history/search.db" "PRAGMA query_only=1" "BEGIN" "SELECT count(*) FROM sqlite_schema" ".backup '$S/summaries.db'" &&
for f in pool.json tasks.json install.json host-id; do if [ -e "$C/$f" ]; then cp -p "$C/$f" "$S/"; fi; done &&
/usr/bin/sqlite3 "$S/vapor.db" "PRAGMA integrity_check" && ls -l "$S")"""
BACK = """vapor update --rollback; vapor daemon stop
(S="$HOME/vapor-before-0.8.0"; D="$HOME/.local/share/vapor"; mkdir -m 700 "$S/after" &&
for f in vapor.db-wal vapor.db-shm vapor.db; do if [ -e "$D/$f" ]; then mv "$D/$f" "$S/after/"; fi; done &&
cp -p "$S/vapor.db" "$D/vapor.db" && ls -l "$D"/vapor.db*)
vapor daemon start; sleep 5; vapor daemon status"""

LOCK = """import sqlite3, sys, time
db = sqlite3.connect(sys.argv[1], timeout=20, isolation_level=None)
db.execute("BEGIN EXCLUSIVE")
print("held", flush=True)
time.sleep(int(sys.argv[2]))
db.execute("ROLLBACK")
print("free", flush=True)"""


def a_person(home):
    """Somebody with a session and a mission of each kind."""
    home.approvals("off")
    home.plan(**{"Say hello": [["say", "Hello."], ["wait"]]})
    me = Person(home, clients=("claude", "codex"))
    return me, me.session("hello", "Say hello"), old_missions(home)


def database(home):
    return home.root / ".local/share/vapor/vapor.db"


def all_right(me, hello, cake):
    """The new version runs and has everything that was there before."""
    me.runs(me.new, within=90)
    me.open()
    came_over(me, cake)
    me.has(hello)
    with contextlib.closing(sqlite3.connect(f"file:{database(me.home)}?mode=ro", uri=True)) as db:
        found = db.execute("PRAGMA integrity_check").fetchall(), db.execute("PRAGMA foreign_key_check").fetchall()
    me.home.check(found == ([("ok",)], []), f"the database isn't whole: {found}")
    me.all_well()


def first_try(me, until_then):
    """The person types `vapor` while the trouble lasts. Returns what stands on the screen after it."""
    screen = me.home.screen("first-try", command=("vapor",))
    until_then(screen)
    me.home.say("what `vapor` said:", screen.text()[:600])
    screen.picture("first-try")
    return screen.text()


@journey(limit=290)
def installer_killed(home):
    """The installer is killed at ten moments. The old service and its sessions go on, and the next try installs the new version."""
    me, hello, cake = a_person(home)
    began = time.monotonic()
    me.install(me.old)
    takes = time.monotonic() - began
    for moment in range(10):
        home.start("installer", "sh", INSTALLER, VAPOR_VERSION=f"v{me.new}", VAPOR_TARGET=me.target)
        time.sleep(takes * (moment + 0.5) / 10)
        installer = home.running.pop("installer")
        signal_group(installer.pid, signal.SIGKILL)
        installer.wait()
        found = home.vapor("--version").split()[1]
        home.say(f"killed after {takes * (moment + 0.5) / 10:.2f} of {takes:.2f} s: `vapor` is {found}")
        home.check(found in (me.old, me.new), f"`vapor --version` says {found}")
        me.runs(me.old)
    me.has(hello)
    me.update()
    all_right(me, hello, cake)


@journey(limit=290)
def service_killed(home):
    """The new service is killed again and again while it takes over the old data. Nothing is missing after that, or there twice."""
    me, hello, cake = a_person(home)
    kills, moments = home.x / "kills.json", [15, 60, 150, 400] if MAC else [5, 15, 30, 60, 100, 150, 250, 400]  # launchd waits ten seconds each time.
    kills.write_text(json.dumps(moments))
    me.install(me.new)
    log = home.x / "logs/service.log"
    first_try(me, lambda _: until(lambda: log.read_text().count("ended with -9") == len(moments), lambda: f"still to kill: {kills.read_text()}", 90))
    all_right(me, hello, cake)


@journey(limit=290)
def database_locked(home):
    """Another program holds the database for half a minute while the new service starts for the first time."""
    me, hello, cake = a_person(home)
    me.install(me.new)
    home.start("lock", sys.executable, "-I", "-c", LOCK, database(home), "30")
    until(lambda: "held" in home.log("lock"), "nobody could lock the database", 30)
    said = first_try(me, lambda _: until(lambda: "free" in home.log("lock"), "the lock is still there", 40))
    if "older than this screen" in said:  # The old service hung on the lock. The person does what `vapor` says then.
        home.check("Run `vapor daemon restart`" in " ".join(said.split()), f"it doesn't say what to do: {said[:300]}")
        home.vapor("daemon", "restart")
    all_right(me, hello, cake)


def must(*argv):
    done = subprocess.run(argv, capture_output=True, text=True)
    if done.returncode:
        raise Miss(f"{argv[0]} ended with {done.returncode}: {done.stderr[-300:]}")


@contextlib.contextmanager
def small_disk(home, folder, megabytes=1500):
    """A disk of its own for this folder."""
    folder.mkdir(mode=0o700, parents=True)
    if MAC:
        must("hdiutil", "create", "-quiet", "-size", f"{megabytes}m", "-fs", "APFS", "-volname", home.root.name, str(home.x / "disk.dmg"))
        must("hdiutil", "attach", "-quiet", "-nobrowse", "-mountpoint", str(folder), str(home.x / "disk.dmg"))
        folder.chmod(0o700)
    else:
        must("sudo", "-n", "mount", "-t", "tmpfs", "-o", f"size={megabytes}m,mode=700,uid={os.getuid()},gid={os.getgid()}", "tmpfs", str(folder))
    try:
        yield
    finally:
        subprocess.run(["hdiutil", "detach", "-quiet", "-force", str(folder)] if MAC else ["sudo", "-n", "umount", "-l", str(folder)])


@contextlib.contextmanager
def full(folder, left):
    """This folder's disk is full, up to `left` bytes."""
    filler = folder / "filler"
    with open(filler, "wb", buffering=0) as file, contextlib.suppress(OSError):
        while (room := shutil.disk_usage(folder).free - left) > 0:
            file.write(os.urandom(min(room, 1 << 20)))
    try:
        yield
    finally:
        filler.unlink()


@journey(limit=290)
def no_space(home):
    """The disk is full, first for the installer and then for the new service. Both say so, and go on once there is space."""
    folder = database(home).parent
    with small_disk(home, folder):
        me, hello, cake = a_person(home)
        with full(folder, left=1 << 20):
            done = home.run("sh", INSTALLER, VAPOR_VERSION=f"v{me.new}", VAPOR_TARGET=me.target)
            home.say(f"the installer ended with {done.returncode}: {done.stderr[-300:]}")
            home.check(done.returncode and "space" in done.stderr.lower(), f"the installer says {(done.stderr or done.stdout)[-300:]}")
            home.check(home.vapor("--version").split()[1] == me.old, "a failed installer changed the version")
            me.runs(me.old)
            me.has(hello)
        me.install(me.new)
        with full(folder, left=64 << 10):
            first_try(me, lambda screen: comes(lambda: not screen.text().endswith("Your sessions go on."), 100))
            home.say("the service's log:", home.log("vapord"))
        all_right(me, hello, cake)


@journey("missions.list", limit=290)
def unreadable_mission(home):
    """One old mission can't be read at first. The others come over, and it follows once it can be read."""
    me, hello, cake = a_person(home)

    def data(text=None):
        """The stored brief of “cake”, or a new one."""
        with contextlib.closing(sqlite3.connect(database(home), timeout=20)) as db, db:
            if text is None:
                return db.execute("SELECT data FROM mission_records WHERE id = 'cake'").fetchone()[0]
            db.execute("UPDATE mission_records SET data = ? WHERE id = 'cake'", (text,))
    home.vapor("daemon", "stop")
    whole = data()
    data(whole[:40])
    me.install(me.new)
    home.vapor("daemon", "start")
    me.runs(me.new)
    found = now_missions(me)
    home.check("links" in found and "cake" not in found, f"the missions are {list(found)}")
    home.check("Mission cake can't be read" in (home.x / "logs/vapord.log").read_text(), f"the log doesn't name the mission: {home.log('vapord')}")
    home.vapor("daemon", "stop")
    data(whole)
    home.vapor("daemon", "start")
    all_right(me, hello, cake)


@journey(limit=290)
def copy_put_back(home):
    """The copy from before the update takes the place of a damaged database, with the commands of the plan for the day."""
    me, hello, cake = a_person(home)

    def old_state():
        return {m["id"]: (m["status"], m["brief"]) for m in json.loads(home.vapor("mission", "list", "--json"))["missions"]}
    before = old_state()
    # This is how `vapor history import` begins the file of the summaries. The command wants port 7845.
    me.act_old("/v1/history/apply", session_id="claude:000000000000000000000001", project="door", changes=[
        {"action": "upsert", "kind": "prompt", "exchange_id": "e_000000000000000000000002", "started_at_secs": 8, "text": "Paint the door"}])
    done = home.run(home.env["SHELL"], "-c", COPY)
    home.say("the copy:", done.stdout, done.stderr)
    home.check(done.returncode == 0 and "\nok\n" in done.stdout, "the copy failed")
    me.update().end()
    home.act(do="mission", id="links", act="archive")
    done = home.run(home.env["SHELL"], "-c", BACK, timeout=120)
    home.say("the copy is put back:", done.stdout, done.stderr)
    home.check(f"ok (vapord {me.old})" in done.stdout, "the old version doesn't run on the copy")
    home.check(old_state() == before, f"the missions are {old_state()} and were {before}")
    me.has(hello)
    me.update()
    all_right(me, hello, cake)
