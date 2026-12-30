# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Run python3 scripts/test-rex-recovery.py target/debug with Rex installed.

Use a private Rex socket, a temporary home, and three synthetic clients. The
test never sends input to, interrupts, or restarts the person's Rex server.
Pass a second bin directory for the 0.7.35 service, or --from-stable DIR
to replace both programs of a recent release while Rex is closed.
Pass --shepherd to run only the checkout and pane closure test.
"""

import argparse
import ast
from contextlib import closing
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("candidate", type=Path)
earlier = parser.add_mutually_exclusive_group()
earlier.add_argument("legacy", nargs="?", type=Path)
earlier.add_argument("--from-stable", type=Path)
earlier.add_argument("--shepherd", action="store_true", help="test a session sweep across pane closure and disconnection")
args = parser.parse_args()
BIN = args.candidate.resolve()
PREVIOUS = args.legacy.resolve() if args.legacy else None
STABLE = args.from_stable.resolve() if args.from_stable else None
REX = shutil.which("rex")
SAMPLES = (Path(__file__).resolve().parents[1] / "crates/vapor-vt/src/samples.rs").read_text()
CLIENTS = ("codex", "agy", "claude")
FAKE = r'''
import json, os, sys, time, uuid
from pathlib import Path

root = Path.home()
name = Path(sys.argv[0]).name
args = sys.argv[1:]
assert root == Path(sys.argv[0]).parents[1]
if not os.isatty(1) or "VAPOR_SESSION_ID" not in os.environ or any(
    a in args for a in ("auth", "--print", "-p", "exec", "app-server")
):
    sys.exit(1)
assert "OSC7577_TOKEN" not in os.environ
option = {"agy": "--conversation", "claude": "--resume", "codex": "resume"}[name]
resume = option in args
if resume:
    conversation = args[args.index(option) + 1]
elif "--session-id" in args:
    conversation = args[args.index("--session-id") + 1]
elif name == "codex":
    # The reader locates the day's folder by the timestamp in the UUID.
    conversation = "01a29d31-8d00-7" + str(uuid.uuid4())[15:]
else:
    conversation = str(uuid.uuid4())
if name == "codex":
    day = Path(os.environ["CODEX_HOME"]) / "sessions/2026/12/22"
    file = day / ("rollout-2026-12-22T10-00-00-" + conversation + ".jsonl")
    if not resume or (root / ".local/state/vapor/rex-recovery/enabled").exists():
        assert args[args.index("--model" if resume else "-m") + 1] == "fixture"
        levels = [a for a in args if a.startswith("model_reasoning_effort=")]
        assert levels in (["model_reasoning_effort=persistent"], ['model_reasoning_effort="persistent"'])
elif name == "claude":
    slug = "".join(c if c.isalnum() else "-" for c in os.getcwd())
    profile = Path(os.environ.get("CLAUDE_CONFIG_DIR", root / ".claude"))
    file = profile / "projects" / slug / (conversation + ".jsonl")
else:
    profile = root / ".gemini/antigravity-cli"
    file = profile / "presence" / (conversation + ".lock")
    (profile / "conversations").mkdir(parents=True, exist_ok=True)
    (profile / "conversations" / (conversation + ".db")).write_text("fixture")
file.parent.mkdir(parents=True, exist_ok=True)
handle = file.open("a")
data = dict(model_provider="openai", cwd=os.getcwd(), id=conversation, source="cli", thread_source="user")
print(json.dumps(dict(type="session_meta", payload=data)), file=handle, flush=True)
# A session without a request is discarded when it ends. Write the first
# request once, in the record each client uses, and keep it on resume.
if not resume:
    if name == "codex":
        item = dict(type="UserMessage", content=[dict(type="text", text="Original prompt")])
        row = dict(type="event_msg", payload=dict(type="item_completed", item=item))
        print(json.dumps(row), file=handle, flush=True)
    elif name == "claude":
        row = dict(type="user", message=dict(role="user", content="Original prompt"))
        print(json.dumps(row), file=handle, flush=True)
    else:
        logs = profile / "brain" / conversation / ".system_generated/logs"
        logs.mkdir(parents=True, exist_ok=True)
        row = dict(step_index=0, type="USER_INPUT", status="DONE",
                   content="<USER_REQUEST>\nOriginal prompt\n</USER_REQUEST>")
        for transcript in ("transcript.jsonl", "transcript_full.jsonl"):
            (logs / transcript).write_text(json.dumps(row) + "\n")
visit = dict(name=name, id=conversation, pid=os.getpid(), wrapper=os.getppid(), resume=resume,
             block=os.environ["REX_BLOCK"], session=os.environ["VAPOR_SESSION_ID"],
             prompts=sum(a.count("Continue the interrupted turn") for a in args),
             replayed=any("Original prompt" in a for a in args))
with (root / "visits").open("a") as log:
    print(json.dumps(visit), file=log)
last = ""
while True:
    view = (root / (name + ".state")).read_text()
    if view == "exit":
        sys.exit(0)
    if view and view != last:
        sys.stdout.buffer.write((root / (name + "-" + view)).read_bytes())
        sys.stdout.buffer.flush()
        last = view
    time.sleep(.05)
'''


def wait_for(predicate, description):
    end = time.monotonic() + 30
    while time.monotonic() < end:
        if predicate():
            return
        time.sleep(.1)
    raise AssertionError(description)


def stop(process, crash=False):
    if process and process.poll() is None:
        if crash:
            process.kill()
        else:
            process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            raise


def gone(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False


def exercise(root, scenario):
    home = root / ".config/vapor"
    home.mkdir(mode=0o700, parents=True)
    (home / "host-id").write_text("fixture-host\n")
    (home / "host-id").chmod(0o600)
    work, tools = root / "project", root / "bin"
    work.mkdir()
    tools.mkdir()
    # Rex saves the command, so keep its path when changing the release underneath it.
    installed = root / "installed"
    installed.symlink_to(STABLE or BIN, target_is_directory=True)
    sock, service_log = root / "v.sock", root / "vapord.log"
    server = "unix://" + str(root / "rex.sock")
    init = root / "init.lua"
    env = dict(HOME=str(root), USER="fixture", SHELL="/bin/sh", TMPDIR=str(root) + "/",
               PATH=f"{tools}:{installed}:/usr/bin:/bin:/usr/sbin:/sbin", TERM="xterm",
               VAPOR_DAEMON_URL="unix://" + str(sock), REX_CONFIG=str(init), REX_SERVER=server,
               VAPOR_AGY_BIN=str(tools / "agy"), VAPOR_CLAUDE_BIN=str(tools / "claude"),
               DO_NOT_TRACK="1", VAPOR_DISABLE_UPDATES="1")
    (root / ".zshenv").write_text("export PATH=" + shlex.quote(env["PATH"]) + "\n")
    guard = """#!/bin/sh
case "$*" in
    *"Inspect one exact pane"*)
        if [ -f "$HOME/drop-view" ] && mkdir "$HOME/view-dropped" 2>/dev/null; then
            echo "$PPID" > "$HOME/view-dropped/observer"
            exit 1
        fi ;;
esac
exec """
    (tools / "rex").write_text(guard + shlex.join([REX, "-S", server, "--autostart=false"]) + ' "$@"\n')
    (tools / "rex").chmod(0o700)
    profiles = dict(agy=".gemini/antigravity-cli", codex=".codex", claude=".claude")

    def cli(*args, directory=installed):
        return subprocess.check_output([directory / "vapor", *args], env=env, cwd=work, timeout=15, text=True)

    def rex(*args, optional=False):
        result = subprocess.run([tools / "rex", "--timeout=3s", *args], cwd=root,
                                env=env, text=True, capture_output=True, timeout=8)
        if optional and result.returncode:
            return None
        result.check_returncode()
        try:
            return json.loads(result.stdout)
        except ValueError:
            return result.stdout

    def start_rex():
        nonlocal terminal
        terminal = subprocess.Popen([REX, "server", "run", "--listen", server, "--state-dir", root / "state",
                                     "--config", init, "--no-fs"],
                                    env=env, cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        wait_for(lambda: (rex("server", "status", "--json", optional=True) or {}).get("pid") == terminal.pid,
                 "private Rex server did not start")

    def start_host(directory=BIN):
        nonlocal host
        sock.unlink(missing_ok=True)  # A crash leaves it behind.
        with service_log.open("a") as log:
            print(f"--- {directory / 'vapord'} starts", file=log, flush=True)
            host = subprocess.Popen([directory / "vapord", "--socket", sock, "--state", home / "pool.json",
                                     "--probe-interval-secs", "0"],
                                    env=env, cwd=work, stdout=log, stderr=log)

        def accepts():  # Its socket is there a moment before that.
            with socket.socket(socket.AF_UNIX) as link:
                return link.connect_ex(str(sock)) == 0
        wait_for(lambda: accepts() and host.poll() is None, "private Vapor service did not start")

    def visits():
        log = root / "visits"
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

    def rows():
        return sorted(line.split()[0] for line in cli("sessions").splitlines() if line.startswith("session-"))

    def records():
        files = (root / ".local/state/vapor/rex-recovery").glob("????????-????-????-????-????????????")
        try:
            return [json.loads(p.read_text()) for p in files]
        except FileNotFoundError:
            return []  # A wrapper consumed a reference during the scan.

    def query(sql):
        database = root / ".local/share/vapor/vapor.db"
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
            return db.execute(sql).fetchall()

    def tasks():
        saved = query("SELECT record_json, facets_json FROM core_tasks WHERE deleted = 0")
        return [(json.loads(record), json.loads(facets)) for record, facets in saved]

    def openings():
        """The key of each session that waits for its pane."""
        return [facets["vapor.opening"] for record, facets in tasks()
                if record["state"] == "launching" and not record.get("rex_block")]

    def undecided():
        """The sessions that ended, and that the service still has to offer or to leave out."""
        return [facets for _, facets in tasks() if "began" in facets.get("vapor.lost", {})]

    def offers():
        """The open items about sessions that ended with Rex."""
        found = json.loads(cli("notification", "ls"))["notifications"]
        return [item for item in found if item["key"] == "rex/ended-sessions"]

    def answer(action):
        item, = offers()
        cli("notification", "answer", item["id"], "--action", action)

    def connection():
        """The program through which the service talks to Rex."""
        found = subprocess.check_output(["/usr/bin/pgrep", "-P", str(host.pid), "-f", " do - "], text=True)
        pid, = map(int, found.split())
        return pid

    def group(block):
        meta = rex("block", "inspect", block, "--json")
        return rex("session", "inspect", meta["session_id"], "--json")

    working = {"codex", "agy"}
    earlier_service = PREVIOUS is not None
    def recorded(batch):
        saved = {(r["session"], r["working"], bool(r.get("earlier_terminal")))
                 for r in records() if r.get("server")}
        return saved == {(v["session"], v["name"] in working, earlier_service) for v in batch}

    def trusted(visit):
        reports = rex("block", "call", "-b", visit["block"], "program_resume_records")
        return any(r["chosen"] and r["trusted"] and r["command"][:3] == ["vapor", "rex", "restore"]
                   and len(r["command"]) == 4 and uuid.UUID(r["command"][3]) for r in reports["records"])

    def ready(count):
        wait_for(lambda: len(visits()) >= count, "missing client launch")
        batch = visits()[-3:]
        wait_for(lambda: recorded(batch), "missing checkpoint or wrong working state")
        assert len(visits()) == count, "duplicate launch"
        return {v["name"]: v for v in batch}

    def verify(count, same):
        current = ready(count)
        for name, visit in current.items():
            assert visit["resume"] and visit["id"] == first[name]["id"]
            assert (visit["block"] == first[name]["block"]) == same
            assert visit["prompts"] == int(name in working) and not visit["replayed"]
        assert rows() == original
        return current

    def process(block):
        return rex("block", "call", "-b", block, "process")

    def interrupt(visit):
        pid = visit["wrapper"]
        assert process(visit["block"])["foreground"]["pid"] == pid
        assert any(r["wrapper"] == pid and r["child"] == visit["pid"] for r in records())
        os.kill(pid, signal.SIGKILL)

    def crash(visited=None):
        """Everything ends at once, as when the power fails. A wrapper that outlives the service
        can't confirm the person's settings, and its record claims no work then."""
        wrappers = [run["wrapper"] for run in visited or records()]
        for pid in wrappers:
            os.kill(pid, signal.SIGSTOP)
        stop(host, True)
        terminal.kill()
        for pid in wrappers:
            os.kill(pid, signal.SIGKILL)
        terminal.wait(timeout=10)

    def launch(name):
        args = ["-m", "fixture", "-c", "model_reasoning_effort=persistent", "--", "Original prompt"]
        rex("new", name, "--json", "--cwd", str(work), "--shell=none", "--keep-open",
            "--", "/usr/bin/env", "PATH=" + env["PATH"], installed / "vapor", name,
            "--approvals", "auto" if PREVIOUS else "off",
            *(args if name == "codex" else []))

    def running(count):
        """The last three clients, once the service knows their conversations."""
        def known():
            open_now = {facets.get("vapor.native_session", {}).get("id") for record, facets in tasks()
                        if record["state"] not in ("exited", "failed")}
            return open_now == {v["id"] for v in visits()[-3:]}
        wait_for(lambda: len(visits()) >= count and known(), "missing client launch")
        assert len(visits()) == count, "duplicate launch"
        return {v["name"]: v for v in visits()[-3:]}

    host = terminal = None
    try:
        start_host(PREVIOUS or installed)
        setup = cli("rex", "recovery", "on", "--continue")
        rule, = [line for line in setup.splitlines() if line.startswith("rex.set(")]
        init.write_text(rule + "\n")
        start_rex()
        # Drop one wrapper's initial server lookup. Its checkpoint must gain
        # the verified server before a restart, even without further activity.
        if not PREVIOUS:
            (root / "drop-view").touch()
        for name in CLIENTS:
            profile = root / profiles[name]
            profile.mkdir(parents=True)
            client = tools / name
            client.write_text("#!" + sys.executable + "\n" + FAKE)
            client.chmod(0o700)
            views = ["IDLE", "WORKING"]
            if name == "agy":
                views.append("COMMAND_APPROVAL")
            for view in views:
                key = ("ANTIGRAVITY" if name == "agy" else name.upper()) + "_" + view
                literal = re.search(r'pub const ' + key + r': &str = (".*?");', SAMPLES, re.S)[1]
                (root / (name + "-" + view)).write_text(ast.literal_eval(literal))
            (root / (name + ".state")).write_text("IDLE" if name == "claude" else "WORKING")
            # The old service predates the login API used by the new CLI.
            cli("harness", "add", "--id", name + ":fixture", "--provider", name,
                "--label", name, "--config-dir", profile, directory=PREVIOUS or installed)
            launch(name)

        first = ready(3)
        if not PREVIOUS:
            observer = int((root / "view-dropped/observer").read_text())
            assert observer in {visit["wrapper"] for visit in first.values()}
            print("The wrapper recovered its server identity after a missed first lookup.")
        if scenario == "shepherd":
            # [shepherd.disk] All three agents started in the same folder.
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=work, env=env, check=True)
            draft = work / "draft.txt"
            draft.write_text("uncommitted work")
            def sweep():
                return json.loads(cli("shepherd", "sweep", "--dir", ".", "--json"))
            def owns_changes():
                return [f for f in sweep()["findings"] if (f.get("git") or {}).get("untracked")]
            wait_for(lambda: sweep()["rex_status"]["state"] == "connected", "no Rex layout")
            rex("block", "close", first["codex"]["block"])
            wait_for(lambda: "Closed in Rex" in cli("sessions"), "no closed session")
            assert not owns_changes(), "another agent is working in that folder"
            for name in ("agy", "claude"):
                rex("block", "close", first[name]["block"])
            wait_for(lambda: any(f["kind"] == "closed_in_rex_with_work" for f in owns_changes()),
                     "the closed panes left unreported work")
            finding, = owns_changes()
            assert finding["kind"] == "closed_in_rex_with_work" and finding["git"]["untracked"] == 1
            assert draft.read_text() == "uncommitted work" and len(visits()) == 3
            stop(terminal)
            wait_for(lambda: sweep()["rex_status"]["state"] == "disconnected",
                     "the sweep used an old layout after Rex stopped")
            assert any(u["scope"] == "rex" for u in sweep()["unknowns"])
            assert draft.read_text() == "uncommitted work" and len(visits()) == 3
            print("Shepherd reported one closed checkout, preserved its draft, and noticed the disconnect.")
            return
        original = rows()
        assert len(original) == 3
        wait_for(lambda: all(map(trusted, first.values())), "Rex did not choose the fixed restore command")
        stop(terminal)
        if PREVIOUS:
            # A quick reopen can keep the registration while the wrapper ID changes.
            start_rex()
            quick = ready(6)
            wait_for(lambda: all(map(trusted, quick.values())), "missing second restore command")
            original = rows()
            assert len(original) == 3 and set(original) == {r["earlier_terminal"] for r in records()}
            for name, visit in quick.items():
                assert visit["resume"] and visit["id"] == first[name]["id"]
                assert visit["block"] == first[name]["block"] and not visit["replayed"]
                assert visit["prompts"] <= int(name in working)
            for record in records():
                assert record["options"]["permissions"] == "fixed-auto" and record["options"]["retries"]
            stop(terminal)
            # The earlier reaper removes terminal sessions except for a
            # resumable Claude conversation. Let it finish before upgrading.
            wait_for(lambda: len(rows()) == 1 and "working" not in cli("sessions"),
                     "the earlier host did not discard the two registrations")
            retained = set(rows())
            assert len(records()) == 3
            stop(host)
            earlier_service = False
            start_host()
            start_rex()
            # A new registration must not turn automatic answers back on.
            # The last checkpoint could predate a request to turn them off.
            working = set()
            resumed = ready(9)
            fresh = {resumed[n]["session"] for n in ("agy", "codex")}
            disabled = {row[0] for row in query("SELECT task FROM _vapor_session_approve WHERE enabled = 0")}
            assert disabled == {"session-" + session for session in fresh}
            for record in records():
                if record["session"] in fresh:
                    options = record["options"]
                    assert options["permissions"] == "off"
                    assert not any(options[k] for k in ("native_review", "launch_questions", "retries", "followup"))
            for name, visit in resumed.items():
                assert visit["resume"] and visit["id"] == first[name]["id"]
                assert visit["block"] == first[name]["block"]
                assert not visit["prompts"] and not visit["replayed"]
            assert len(set(rows())) == 3 and set(rows()).intersection(original) == retained
            print("Upgrade while Rex was closed reopened all three conversations without a prompt.")
            return
        start_rex()
        current = verify(6, same=True)
        # Change who is working. An approval belongs to the person.
        (root / "agy.state").write_text("COMMAND_APPROVAL")
        (root / "claude.state").write_text("WORKING")
        working = {"codex", "claude"}
        wait_for(lambda: recorded(current.values()) and "waiting" in cli("sessions"),
                 "missing activity or pending approval")
        if scenario == "late service":
            crash()
            if STABLE:
                installed.unlink()
                installed.symlink_to(BIN, target_is_directory=True)
            start_rex()
            def restoring():
                return all((rex("block", "call", "-b", v["block"], "process", optional=True) or {})
                           .get("foreground", {}).get("name") == "vapor" for v in current.values())
            wait_for(restoring, "Rex did not start the three wrappers before the service")
            assert len(visits()) == 6, "reopened a client without the service"
            start_host()
            verify(9, same=True)
            print("Restart with a late service kept all conversations and prompted only working clients.")
            return

        old = current["codex"]
        block = old["block"]
        meta, before = rex("block", "inspect", block, "--json"), group(block)
        shell = process(block)["child"]["pid"]
        assert shell != old["wrapper"]
        interrupt(old)
        wait_for(lambda: process(block).get("foreground", {}).get("pid") == shell, "shell not ready")
        rex("send", "-b", block, "DRAFT TEXT TO KEEP")
        wait_for(lambda: len(visits()) >= 7, "the lost session was not opened again")
        new = visits()[-1]
        assert new["id"] == old["id"] and new["block"] != block and new["resume"]
        assert new["prompts"] == 1 and not new["replayed"]
        assert "DRAFT TEXT TO KEEP" in rex("capture", "-b", block, "--trim")
        assert rex("block", "inspect", block, "--json")["block"]["label"] == meta["block"]["label"]
        assert group(block)["active_window_id"] == before["active_window_id"]
        # The 0.8.5 archive predates the Rex group icons.
        assert group(new["block"])["label"] in ("Sessions", "◎ Sessions")
        assert len(visits()) == 7 and rows() == original
        print("A lost session opened in Vapor's group and left the old shell, draft, focus, and label alone.")

        # Stop the service after it wrote down the opening, and before Rex heard of it.
        rex_link, lost = connection(), current["agy"]
        os.kill(rex_link, signal.SIGSTOP)
        interrupt(lost)
        wait_for(lambda: openings() and all(r["session"] != lost["session"] for r in records()),
                 "the service did not write down the opening")
        crash()
        os.kill(rex_link, signal.SIGKILL)
        assert len(visits()) == 7
        # Withhold the disposable server's layout, keeping its machine identity
        # and normal resume support. --restore=false would disable reporting.
        (root / "state/servers").rename(root / "lost-layout")
        start_rex()
        start_host()
        current = verify(10, same=False)
        print("A fresh layout recovered each conversation once, including an interrupted opening.")

        # Rex closes a pane with a hangup. So a pane whose program ended by another signal was
        # not closed by the person, also when nobody was there to see it. Without the service,
        # a wrapper can't confirm the person's settings, and its record claims no work.
        old = current["claude"]
        marks = root / ".local/state/vapor/rex-recovery"
        stop(host)
        wait_for(lambda: any(r["session"] == old["session"] and not r["working"] for r in records()),
                 "the wrapper kept claiming work without the service")
        os.kill(old["wrapper"], signal.SIGTERM)
        wait_for(lambda: any(marks.glob("*.ended")), "the wrapper did not record the signal")
        wait_for(lambda: gone(old["wrapper"]), "the signal did not end the wrapper")
        rex("block", "close", old["block"])
        start_host()
        wait_for(lambda: len(visits()) >= 11, "the session that a signal ended was not reopened")
        new = visits()[-1]
        assert new["name"] == "claude" and new["id"] == old["id"] and new["resume"]
        assert new["block"] != old["block"] and not new["prompts"] and not new["replayed"]
        # The session goes on with the settings of that last record.
        working = {"codex"}
        wait_for(lambda: recorded([current["codex"], current["agy"], new]) and not any(marks.glob("*.ended")),
                 "the reopened session did not replace the marked record")
        assert len(visits()) == 11 and rows() == original
        current["claude"] = new
        print("A session whose wrapper a signal ended opened again after its pane was gone.")

        rex("block", "close", current["codex"]["block"])
        (root / "agy.state").write_text("exit")
        wait_for(lambda: "Closed in Rex" in cli("sessions") and len(records()) == 1,
                 "deliberate close or normal exit did not retire its checkpoint")
        cli("rex", "recovery", "off")
        interrupt(current["claude"])
        wait_for(lambda: "working" not in cli("sessions") and "idle " not in cli("sessions"),
                 "service did not observe the last wrapper exit")
        assert len(visits()) == 11
        print("Normal exit, pane close, and opt-out stayed closed.")

        # [sessions.reopen] The CLI can show the exit before SQLite records the loss.
        # Restarting Rex in that gap can add this session to the next three.
        def ended_alone():
            for record, facets in tasks():
                if record.get("session_id") == current["claude"]["session"]:
                    lost = facets.get("vapor.lost", {})
                    return record["state"] == "failed" and "at" in lost and "began" not in lost
            return False

        wait_for(ended_alone, "the session that ended alone was not settled")
        assert not undecided() and not offers()
        for name in CLIENTS:
            (root / (name + ".state")).write_text("IDLE")
            launch(name)
        before = running(14)
        stop(terminal)
        start_rex()
        wait_for(offers, "nothing offered the sessions that ended with Rex")
        wait_for(lambda: [item["title"] for item in offers()] == ["3 sessions ended with Rex."],
                 "the item counted the wrong sessions")
        answer("approve")
        after = running(17)
        for name, visit in after.items():
            assert visit["resume"] and visit["id"] == before[name]["id"]
            assert visit["block"] != before[name]["block"]
            assert not visit["prompts"] and not visit["replayed"]
        assert not offers() and not undecided()
        # The same after a restart of the machine. The item outlives the service.
        crash(after.values())
        start_rex()
        start_host()
        wait_for(lambda: [item["title"] for item in offers()] == ["3 sessions ended with Rex."],
                 "nothing offered the sessions that ended with the machine")
        shown = offers()
        stop(host)
        start_host()
        assert offers() == shown
        answer("dismiss")
        wait_for(lambda: not undecided(), "the dismissed sessions were not settled")
        assert not offers() and len(visits()) == 17
        print("Without recovery, one item offered the sessions that ended with Rex and opened each once.")
    except Exception:
        if host:
            state = "was running" if host.poll() is None else f"had ended with {host.returncode}"
            said = service_log.read_text(errors="replace")[-4000:]
            print(f"Vapor's service {state}. It last said:\n{said}", file=sys.stderr)
        raise
    finally:
        try:
            stop(terminal)
        finally:
            stop(host)


if __name__ == "__main__":
    if not REX:
        raise SystemExit("Install Rex to run the recovery test.")
    os.umask(0o077)
    # A fourth automatic reopen in ten minutes stops. Give each sequence
    # its own conversations and server, keeping the limit in effect.
    if args.shepherd:
        scenarios = ["shepherd"]
    elif PREVIOUS:
        scenarios = ["upgrade"]
    elif STABLE:
        scenarios = ["late service"]
    else:
        scenarios = ["late service", "lost layout", "shepherd"]
    for scenario in scenarios:
        with tempfile.TemporaryDirectory(prefix="vapor-rex-", dir="/tmp") as temp:
            exercise(Path(temp).resolve(), scenario)
