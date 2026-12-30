# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Stands in for the part of the system that keeps Vapor's daemon running: launchd on macOS, systemd on Linux.

    service.py run                         keeps the daemon of this home running
    service.py launchctl print …           asks it, as Vapor asks the system
    service.py systemctl --user show …

It reads the file that `vapor daemon install` wrote, gives the daemon the environment that the system would give it, and starts
it again by the rules of that file. A trial has several homes at once, so it adds the socket of this home, and the variables
that keep the daemon from calling out."""
import ctypes, json, os, platform, plistlib, shlex, signal, socket, subprocess, sys, threading, time
from pathlib import Path

MAC = platform.system() == "Darwin"
HOME = Path(os.environ["HOME"])
DOOR, LOG = HOME / ".trial/service.sock", HOME / ".trial/logs/vapord.log"
KILLS = HOME / ".trial/kills.json"  # how many milliseconds each of the next starts may live, for a journey that needs that
LABEL, UNIT = "town.vapor.vapord", "vapord.service"
FILE = HOME / (f"Library/LaunchAgents/{LABEL}.plist" if MAC else f".config/systemd/user/{UNIT}")
AGAIN, PATIENCE = (10, 20) if MAC else (2, 25)  # seconds until the next start, and until a stop becomes a kill
STOPS = {0, -signal.SIGHUP, -signal.SIGINT, -signal.SIGTERM, -signal.SIGPIPE}  # systemd calls these clean


def say(*words):
    print(time.strftime("%H:%M:%S"), *words, flush=True)


def running(pid):
    """The number that macOS gives to what runs in this process. Each program that starts there gets another one."""
    about = (ctypes.c_uint64 * 7)()
    ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidinfo(pid, 17, ctypes.c_uint64(0), about, ctypes.sizeof(about))  # PROC_PIDUNIQIDENTIFIERINFO
    return about[4] & 0xFFFFFFFF  # p_idversion


def told():
    """What the service file says: the program with its arguments, and its variables."""
    if MAC:
        file = plistlib.loads(FILE.read_bytes())
        return file["ProgramArguments"], file.get("EnvironmentVariables", {})
    lines = [line.split("=", 1) for line in FILE.read_text().splitlines() if "=" in line]
    return (next(shlex.split(value) for key, value in lines if key == "ExecStart"),
            dict(shlex.split(value)[0].split("=", 1) for key, value in lines if key == "Environment"))


class Service:
    def __init__(self):
        self.lock = threading.RLock()
        self.loaded, self.program, self.began, self.stopping, self.waits, self.runs = False, None, 0, False, False, 0
        self.programs = set()  # what ran in its process whenever somebody asked

    def start(self):
        with self.lock:
            if self.program:
                return
            command, more = told()
            system = {k: v for k, v in os.environ.items() if k in ("HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "XDG_RUNTIME_DIR")}
            ours = {k: v for k, v in os.environ.items() if k.startswith("VAPOR_") or k in ("REX_AUTOSTART", "DO_NOT_TRACK")}
            with open(LOG, "ab") as log:
                # launchd would start it in /. Here it starts in the home, so that `run.py` finds it when it has to end everything.
                self.program = subprocess.Popen([*command, "--socket", str(HOME / ".trial/d.sock")], cwd=HOME, stdin=subprocess.DEVNULL,
                                                stdout=log, stderr=log, start_new_session=True,
                                                env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", **system, **ours, **more})
            self.began, self.stopping, self.waits, self.runs, self.programs = time.monotonic(), False, False, self.runs + 1, set()
            say(f"starts {os.path.realpath(command[0])} as {self.program.pid}")
            threading.Thread(target=self.watch, args=(self.program,), daemon=True).start()
            kills = json.loads(KILLS.read_text()) if KILLS.exists() else []
            if kills:
                threading.Timer(kills[0] / 1000, self.program.kill).start()
                KILLS.write_text(json.dumps(kills[1:]))

    def watch(self, program):
        code = program.wait()
        with self.lock:
            say(f"{program.pid} ended with {code} after {time.monotonic() - self.began:.1f} s,", "as asked" if self.stopping else "by itself")
            if self.program is not program:
                return
            self.program = None
            # KeepAlive with SuccessfulExit = false, or Restart=on-failure with RestartForceExitStatus=75.
            self.waits = self.loaded and not self.stopping and (code != 0 if MAC else code not in STOPS)
            pause = AGAIN - (time.monotonic() - self.began if MAC else 0)
        if self.waits:
            time.sleep(max(0, pause))
            if self.waits:
                self.start()

    def stop(self):
        """A request to end, and no mercy when it takes too long."""
        with self.lock:
            program, self.stopping, self.waits = self.program, True, False
        if not program:
            return
        program.terminate()
        try:
            program.wait(PATIENCE)
        except subprocess.TimeoutExpired:
            say(f"{program.pid} is still there after {PATIENCE} s")
            program.kill()
            program.wait()
        while self.program is program:
            time.sleep(0.01)

    # What Vapor asks, and what the system answers: (exit code, output, errors)

    def launchctl(self, verb, *args):
        if verb == "bootstrap":
            if self.loaded:
                return 5, "", "Bootstrap failed: 5: Input/output error\n"
            self.loaded = True
            self.start()
            return 0, "", ""
        if verb not in ("print", "kickstart", "kill", "bootout"):
            return 64, "", f"The stand-in doesn't know {verb}.\n"
        if not self.loaded:
            return (3, "", "Boot-out failed: 3: No such process\n") if verb == "bootout" else (
                113, "", f'Bad request.\nCould not find service "{LABEL}" in domain for user gui: {os.getuid()}\n')
        if verb == "print":
            with self.lock:
                state = "SIGTERMed" if self.program and self.stopping else "running" if self.program else "not running"
                pid = ""
                if self.program:
                    self.programs.add(running(self.program.pid))
                    pid = f"\tpid = {self.program.pid}\n\texecs = {len(self.programs)}\n"
            return 0, f"{args[0]} = {{\n\tpath = {FILE}\n\ttype = LaunchAgent\n\tstate = {state}\n\n\truns = {self.runs}\n{pid}\tlast exit code = 0\n}}\n", ""
        if verb == "kill":
            with self.lock:
                if not self.program:
                    return 3, "", "No process to signal.\n"
                self.program.send_signal(signal.Signals[args[0]])
            return 0, "", ""
        if verb == "bootout" or "-k" in args:
            self.stop()
        if verb == "bootout":
            self.loaded = False
        else:
            self.start()
        return 0, "", ""

    def systemctl(self, *args):
        verb, *args = [a for a in args if a != "--user"]
        there = FILE.is_file()
        if verb == "daemon-reload":
            return 0, "", ""
        if verb == "show":
            with self.lock:
                state, pid = ("active", self.program.pid) if self.program else ("activating" if self.waits else "inactive", 0)
            return 0, f"LoadState={'loaded' if there else 'not-found'}\nActiveState={state}\nMainPID={pid}\n", ""
        if verb == "is-active":
            return (0, "active\n", "") if self.program else (3, "inactive\n", "")
        if verb not in ("enable", "disable", "start", "restart", "stop"):
            return 1, "", f"The stand-in doesn't know {verb}.\n"
        if not there:
            return 5, "", f"Unit {UNIT} not found.\n"
        if verb in ("stop", "restart") or (verb == "disable" and "--now" in args):
            self.stop()
        if verb in ("start", "restart") or (verb == "enable" and "--now" in args):
            self.loaded = True
            self.start()
        return 0, "", ""

    def serve(self, connection):
        with connection, connection.makefile("rwb") as f:
            name, *args = json.loads(f.readline())
            say(name, *args)
            try:
                answer = getattr(self, name)(*args)
            except (OSError, ValueError, KeyError, StopIteration) as e:
                answer = 1, "", f"The stand-in failed: {type(e).__name__}: {e}\n"
            f.write(json.dumps(answer).encode() + b"\n")


def run():
    service = Service()

    def end(*_):
        service.stop()
        os._exit(0)
    with socket.socket(socket.AF_UNIX) as door:
        door.bind(str(DOOR))
        door.listen(8)
        signal.signal(signal.SIGTERM, lambda *_: threading.Thread(target=end).start())
        while True:
            threading.Thread(target=service.serve, args=(door.accept()[0],), daemon=True).start()


def ask(*words):
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(str(DOOR))
        with s.makefile("rwb") as f:
            f.write(json.dumps(words).encode() + b"\n")
            f.flush()
            code, out, err = json.loads(f.readline())
    sys.stdout.write(out)
    sys.stderr.write(err)
    return code


if __name__ == "__main__":
    sys.exit(run() if sys.argv[1:] == ["run"] else ask(*sys.argv[1:]))
