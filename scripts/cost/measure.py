"""What the live lines cost the daemon. Everything is made up and lies in a new folder under /tmp.
Argument: the folder with the release programs."""
import ctypes, heapq, http.client, json, os, platform, random, shutil, signal, socket, subprocess, sys, tempfile, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from rows import KINDS, MAKE, dump, place, stamp, talk

BIN, MAC = sys.argv[1], platform.system() == "Darwin"
SECS = float(os.environ.get("COST_SECS", 40))
# Rows and bytes a minute of real records. Busy is the 90th percentile of a busy minute.
BUSY = {"claude": (65, 2550), "codex": (70, 4300), "antigravity": (12, 3750)}
LINE = {"claude": (60, 2550), "codex": (60, 4300), "antigravity": (60, 3750)}
FIT = {"claude": 1.05, "codex": 1.55, "antigravity": 1.08}


def used(pid):
    """Seconds of processor time so far, and bytes in memory."""
    if MAC:
        lib, tb, b = ctypes.CDLL("/usr/lib/libproc.dylib"), (ctypes.c_uint32 * 2)(), (ctypes.c_uint64 * 64)()
        ctypes.CDLL(None).mach_timebase_info(tb)
        if lib.proc_pid_rusage(pid, 4, ctypes.byref(b)):
            raise OSError("rusage")
        return (b[2] + b[3]) * tb[0] / tb[1] / 1e9, b[9]
    memory = next(int(l.split()[1]) * 1024 for l in open(f"/proc/{pid}/status") if l.startswith("VmRSS"))
    # The clock of another process, as clock_getcpuclockid(3) names it. It counts in nanoseconds.
    return time.clock_gettime_ns((~pid << 3) | 2) / 1e9, memory


class Daemon:
    def __init__(self, count):
        self.home = tempfile.mkdtemp(prefix="vapor-cost-", dir="/tmp")
        self.count = count
        with socket.create_server(("127.0.0.1", 0)) as s:
            self.port = s.getsockname()[1]
        self.records()
        env = {"HOME": self.home, "PATH": f"{BIN}:/usr/bin:/bin", "TMPDIR": self.home, "LANG": "C.UTF-8", "REX_AUTOSTART": "0", "DO_NOT_TRACK": "1",
               "VAPOR_DISABLE_UPDATES": "1", "VAPOR_BROWSER_URL": "http://127.0.0.1:9"}
        self.log = open(f"{self.home}/daemon.log", "wb")
        self.program = subprocess.Popen([f"{BIN}/vapord", "--listen", f"127.0.0.1:{self.port}", "--socket", f"{self.home}/d.sock", "--state", f"{self.home}/.config/vapor/pool.json"],
                                        env=env, cwd=self.home, stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log, start_new_session=True)
        token = f"{self.home}/.local/share/vapor/local-token"
        until = time.monotonic() + 60
        while time.monotonic() < until:
            with socket.socket() as s:
                if s.connect_ex(("127.0.0.1", self.port)) == 0 and os.path.exists(token):
                    break
            time.sleep(.2)
        else:
            raise SystemExit("the daemon didn't start: " + open(f"{self.home}/daemon.log").read()[-800:])
        self.token = open(token).read().strip()
        self.got = {"events": 0, "bytes": 0, "lines": 0, "words": 0}
        self.lines, self.sessions = {}, 0
        self.feed()

    def records(self):
        now, conf = int(time.time()), f"{self.home}/.config/vapor"
        os.makedirs(conf)
        login = lambda c: {"id": f"{c}:1", "label": "sam@example.com", "provider": c, "pinned_host": None, "config_dir": None, "readiness": "ready",
                           "usage": None, "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": True}
        json.dump({"generated_at_secs": now, "accounts": [login(c) for c in MAKE], "leases": [], "metadata": {}}, open(f"{conf}/pool.json", "w"))
        tasks = []
        for n, kind in enumerate(KINDS[:self.count]):
            tasks.append({"id": f"s{n}", "prompt": "Fix the parser", "title": f"Session {n}", "provider": kind, "cwd": "/work/app", "project": "app", "rex_session": "",
                          "rex_window": None, "rex_block": None, "account_id": f"{kind}:1", "session_id": f"w{n}", "pid": None, "state": "working", "headline": "",
                          "created_at_secs": now, "updated_at_secs": now, "host_id": None, "tier": None, "model": None, "attention": None,
                          "facets": {"vapor.native_session": {"provider": kind, "id": talk(n), "account_id": f"{kind}:1"}}})
            path = place(self.home, n)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            rows = MAKE[kind](random.Random(n), {"claude": 5000, "codex": 4300, "antigravity": 3750}[kind])
            with open(path, "wb") as f:
                if n in (0, 5, 12):  # Three are large. Their start is a hole, which takes no room on the disk.
                    f.truncate(2 << 30), f.seek(2 << 30), f.write(b"\n")
                size, want = 0, {"claude": 3_000_000, "codex": 1_500_000, "antigravity": 400_000}[kind]
                while size < want:
                    size += f.write(dump(next(rows)))
                if kind == "claude":  # Each has a workflow that goes on.
                    f.write(dump({"type": "user", "timestamp": stamp(now), "message": {"role": "user", "content": []}, "toolUseResult": {
                        "status": "async_launched", "runId": f"wf_{n}", "workflowName": "sort-menu", "taskId": f"w{n}"}}))
                    run = f"{path.removesuffix('.jsonl')}/subagents/workflows/wf_{n}"
                    os.makedirs(run)
                    with open(f"{run}/journal.jsonl", "wb") as journal:
                        journal.writelines(dump({"type": "started", "key": "0a", "agentId": f"a{i}"}) for i in range(12))
                if kind == "antigravity":  # It left a command in the background, and keeps a list.
                    f.write(dump({"step_index": 9000, "type": "GENERIC", "status": "RUNNING", "content": "Tool is running as a background task with task id: t/task-1"}))
            if kind == "antigravity":
                open(os.path.join(os.path.dirname(path), "transcript.jsonl"), "w").close()
        json.dump(tasks, open(f"{conf}/tasks.json", "w"))

    def ask(self, method, path, body=None, timeout=60):
        line = http.client.HTTPConnection("127.0.0.1", self.port, timeout=timeout)
        line.request(method, path, body, {"Authorization": f"Bearer {self.token}", "Content-Type": "application/json", "x-vapor-process": str(os.getpid())})
        return line, line.getresponse()

    def feed(self):
        # It can be quiet for longer than any timeout.
        self.line, reply = self.ask("GET", "/v1/home/feed?format=1", timeout=None)
        if reply.status != 200:
            raise SystemExit(f"the feed got {reply.status}")
        first = json.loads(reply.readline())
        self.sessions = len(first.get("sessions") or next(iter(first.values())).get("sessions") or [])

        def read():
            while line := reply.readline():
                event = json.loads(line)
                home = event if "version" in event else next(iter(event.values()))
                self.got["events"] += 1
                self.got["bytes"] += len(line)
                self.got["words"] += len(home.get("recent") or [])
                for now in home.get("live") or []:
                    self.got["lines"] += 1
                    self.lines[now["id"]] = now["live"]
        threading.Thread(target=read, daemon=True).start()

    def look(self, tiles, rows):
        names = lambda n: [f"s{i}" for i in range(n)]
        line, reply = self.ask("POST", "/v1/home/act", json.dumps({"do": "look", "sessions": names(tiles), "rows": names(rows)}))
        reply.read(), line.close()
        if reply.status != 200:
            raise SystemExit(f"the look got {reply.status}")

    def phase(self, name, secs=SECS):
        before, start, (cpu, _) = dict(self.got), time.monotonic(), used(self.program.pid)
        time.sleep(secs)
        (then, memory), took = used(self.program.pid), time.monotonic() - start
        got = {k: v - before[k] for k, v in self.got.items()}
        print(f"  {name:46} {100 * (then - cpu) / took:6.3f}% of a core   {memory / 1e6:6.1f} MB   {got}", flush=True)

    def end(self):
        self.program.terminate()
        try:
            self.program.wait(20)
        except subprocess.TimeoutExpired:
            self.program.kill()
        shutil.rmtree(self.home, ignore_errors=True)


class Writers:
    """These sessions go on, each at its client's own pace."""

    def __init__(self, home, count, rate):
        self.over, self.rows, self.bytes = False, 0, 0
        heap = []
        for n in range(count):
            each, size = rate[KINDS[n]]
            rows = MAKE[KINDS[n]](random.Random(1000 + n), size * FIT[KINDS[n]])
            heap.append((time.monotonic() + random.random() * 60 / each, n, open(place(home, n), "ab", buffering=0), rows, 60 / each))
        heapq.heapify(heap)

        def write():
            while not self.over:
                at, n, file, rows, every = heapq.heappop(heap)
                time.sleep(max(0, at - time.monotonic()))
                self.bytes += file.write(dump(next(rows)))
                self.rows += 1
                if KINDS[n] == "claude" and self.rows % 5 == 0:  # One of its agents ends, with a long answer.
                    with open(f"{place(home, n).removesuffix('.jsonl')}/subagents/workflows/wf_{n}/journal.jsonl", "ab") as journal:
                        journal.write(dump({"type": "result", "key": "0a", "agentId": f"a{self.rows}", "result": "x" * 6000}))
                heapq.heappush(heap, (max(at + every, time.monotonic() - 1), n, file, rows, every))
        self.began = time.monotonic()
        self.thread = threading.Thread(target=write, daemon=True)
        self.thread.start()

    def end(self):
        self.over = True
        self.thread.join(10)
        took = time.monotonic() - self.began
        print(f"  (they wrote {self.rows * 60 / took:.0f} rows and {self.bytes * 60 / took / 1e6:.2f} MB a minute)", flush=True)


class Wrappers:
    """What the wrappers of the sessions that write say of their terminals. Codex names a command that begins or ends, about
    eighteen times a minute, and Claude Code a number that changes, three times a minute. Each time with a new connection."""

    def __init__(self, daemon, count):
        self.over, self.told, self.wrong = False, 0, set()
        every = {"codex": 60 / 18, "claude": 60 / 3}
        heap = [(time.monotonic() + random.random() * every[KINDS[n]], n, 0) for n in range(count) if KINDS[n] in every]
        heapq.heapify(heap)

        def tell(n, turn):
            line = http.client.HTTPConnection("localhost", timeout=20)
            line.sock = socket.socket(socket.AF_UNIX)
            line.sock.connect(f"{daemon.home}/d.sock")
            sight = {"beside": 1, **({"runs": "cargo test"} if turn % 2 else {})} if KINDS[n] == "codex" else {"beside": 1 + turn % 3}
            line.request("PUT", f"/v1/sessions/w{n}/sight", json.dumps(sight), {"Authorization": f"Bearer {daemon.token}", "Content-Type": "application/json"})
            reply = line.getresponse()
            reply.read(), line.close()
            self.told += 1
            if reply.status != 204:
                self.wrong.add(reply.status)

        def talk():
            while not self.over:
                at, n, turn = heapq.heappop(heap)
                time.sleep(max(0, at - time.monotonic()))
                tell(n, turn)
                heapq.heappush(heap, (at + every[KINDS[n]], n, turn + 1))
        self.began = time.monotonic()
        self.thread = threading.Thread(target=talk, daemon=True)
        self.thread.start()

    def end(self):
        self.over = True
        self.thread.join(30)
        print(f"  (their wrappers told {self.told * 60 / (time.monotonic() - self.began):.0f} sights a minute, and other answers than 204 were {self.wrong or 'none'})", flush=True)


def run(count, writers, rate, tiles, title):
    print(f"\n{title}", flush=True)
    d = Daemon(count)
    try:
        print(f"  {d.sessions} sessions on the screen", flush=True)
        time.sleep(20)
        d.phase("a screen that shows none of them")
        w = Writers(d.home, writers, rate)
        d.phase("the same while they write")
        v = Wrappers(d, writers)
        d.phase("the same while their wrappers tell")
        d.look(tiles, 0), time.sleep(8)
        d.phase(f"{tiles} with their last words")
        d.look(0, count), time.sleep(8)
        d.phase(f"{count} rows with a live line")
        print("   ", dict(list(d.lines.items())[:12]), flush=True)
        d.look(tiles, count), time.sleep(8)
        d.phase(f"{count} rows, and {tiles} of them with words")
        d.look(count, 0), time.sleep(8)
        d.phase(f"{count} with their last words and a line")
        w.end(), v.end()
        d.look(tiles, count), time.sleep(12)
        d.phase(f"{count} rows and {tiles} tiles, nobody writes")
    finally:
        d.end()


print(platform.platform(), platform.machine(), os.cpu_count(), "cores", flush=True)
run(20, 10, BUSY, 6, "Twenty sessions. Ten write as in the busiest tenth of real minutes.")
run(40, 40, LINE, 9, "Forty sessions. Each writes a row a second.")
