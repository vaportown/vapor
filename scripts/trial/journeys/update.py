# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""The update from 0.7.85, the way back, and what can go wrong on the way."""
import json, os, re, time
from pathlib import Path

import gh
from home import comes, until
from journeys import journey
from update import Person, Session, program


def prompts(home, session):
    """What was typed into this session's client."""
    return [call["prompt"] for call in home.calls("prompt") if call["pid"] == session.pid]


def ended(home, session):
    """How the programs ended that this session's client ran: their code and their words."""
    return [(call["code"], call["text"]) for call in home.calls("program ended") if call["pid"] == session.pid]


def answers(home, session):
    """Each answer that a permission request of this session's client got, however it came."""
    return ([call["choice"] for call in home.calls("answered") if call["pid"] == session.pid]
            + ["Yes, from the hook" for call in home.calls("hook") if call["pid"] == session.pid and call["allow"]])


def date(seconds):
    """A time from now on, as `vapor ask --expires-at` wants it."""
    return time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() + seconds))


def second_login(home):
    """Bea signs in to Claude, too."""
    folder = home.login("claude", "bea@example.com", ".claude-bea")
    home.vapor("harness", "add", "--id", "claude:bea", "--label", "Bea", "--email", "bea@example.com", "--provider", "claude", "--config-dir", str(folder))


def goes_on(home, session, request, login="bea@example.com"):
    """The session in its pane with the other login. Its new client has the last request: in the same conversation, or in a file that it is
    told to read."""
    def found():
        its = [c for c in home.clients() if c["session"] == session.id]
        return its[0] if len(its) == 1 and its[0]["pid"] != session.pid else None
    client = until(found, lambda: f"{session.name} doesn't go on: {(session.tab or home.app).text()[-300:]}", 90)
    told = until(lambda: [call["prompt"] for call in home.calls("prompt") if call["pid"] == client["pid"]], f"{session.name} isn't told to go on", 30)[0]
    file = re.search(r"/[^`\s]+/handoff-\w+\.json", told)
    # The client gets a new ID with the copy of the conversation. The digits of its pid can be part of any other ID.
    same = lambda: next((c["id"] for c in home.clients() if c["pid"] == client["pid"]), None)
    files = [Path(file[0])] if file else home.root.glob(f".claude-bea/projects/*/{until(same, f'the client of {session.name} ended')}.jsonl")
    home.check(any(request in f.read_text() for f in files), f"“{request}” doesn't reach the client that goes on with {session.name}. It is told: {told[:500]}")
    home.check(client["login"] == login, f"{session.name} goes on as {client['login']}")
    if session.tab:
        session.tab.picture(f"goes-on-{session.name}")
    return Session(session.name, session.tab, client)


@journey("sessions.count", limit=290)
def sessions_go_on(home):
    """Sessions that work, wait, and are idle go on through the update, the way back, and a second update."""
    home.approvals("off")
    home.plan(**{
        "Write the text": [["work", 60, "Writing"], ["say", "Here is the text."], ["wait"]],
        "Clean up": [["run", "rm -rf build", "Remove the old build"], ["work", 1], ["say", "Cleaned."], ["wait"]],
        "Say hello": [["say", "Hello."], ["wait"]]})
    me = Person(home, moves=True)
    writer = me.session("writer", "Write the text")
    asks = me.session("asks", "Clean up")
    idle = [me.session(client, "Say hello", client) for client in ("codex", "agy")]
    every = [writer, asks, *idle]

    def well():
        me.has(*every)
        found = sum(line.startswith("session-") for line in home.vapor("sessions").splitlines())
        home.check(found == len(every), f"`vapor sessions` names {found} sessions")
    well()
    screen = me.update()
    well()
    screen.sees("Waiting for you to approve a command", "Open")
    screen.picture("updated")
    screen.tap("Open")
    home.front("rm -rf build")
    home.app.key("enter")
    asks.tab.sees("Cleaned.")
    me.moved(*idle)
    well()
    screen.end()
    me.go_back()
    well()
    screen = me.update()
    screen.picture("updated-again")
    well()
    screen.type("Say goodbye")
    screen.key("enter")
    home.client("Say goodbye", 40)
    screen.sees("Say goodbye", "4 idle")
    screen.picture("a-new-session")
    me.over(*every)
    me.all_well()


@journey("sessions.reopen", limit=290)
def rex_quits(home):
    """With session recovery on, Rex quits after the update and starts again. Each session comes back once, in its own tab, also one
    that still ran the old version."""
    home.approvals("off")
    home.plan(**{"Say hello": [["say", "Hello."], ["wait"]], "Write the text": [["work", 1], ["say", "The first page stands."], ["did", "read", "notes.txt"], ["work", 600]]})
    me = Person(home, moves=True)
    rule = next(line for line in home.vapor("rex", "recovery", "on", "--continue").splitlines() if line.startswith("rex.set"))
    settings = home.root / ".config/rex/init.lua"
    settings.parent.mkdir(parents=True, exist_ok=True)
    settings.write_text(rule + "\n")
    home.run("rex", "config", "reload")
    app, tabs, every = home.app, [], []
    group = app.call("session.create", label="Mine")["session_id"]
    for client, prompt in (("claude", "Say hello"), ("codex", "Say hello"), ("agy", "Say hello"), ("claude", "Write the text")):
        # The person's own shell, because Rex remembers only what runs in its pane directly.
        before = {c["pid"] for c in home.clients()}
        shell = {"flavor": "com.superlogical.terminal.shell", "options": {"cwd": str(home.root / "work"), "login": False}}
        tabs.append((group, app.call("session.new_window", session_id=group, window_label=client, layout={"block": shell})["window_id"]))
        app.show(*tabs[-1])
        until(lambda: app.text().strip(), "the shell says nothing")
        app.type(f"vapor {client}")
        app.key("enter")
        new = until(lambda: next((c for c in home.clients() if c["pid"] not in before), None), lambda: f"{client} doesn't start: {app.text()[-300:]}", 40)
        time.sleep(1)
        app.type(prompt)
        app.key("enter")
        until(lambda: any(call["pid"] == new["pid"] for call in home.calls("prompt")), f"{client} didn't get its prompt")
        every.append(Session(client, None, new))
    screen = me.update()
    home.check("Session recovery: on" in home.vapor("rex", "status"), "session recovery is off after the update")
    me.moved(*every[:3])
    me.has(*every)
    screen.end()
    saved = home.root / ".local/state/vapor/rex-recovery"
    until(lambda: sum(len(file.name) == 36 for file in saved.iterdir()) == 4, lambda: f"not every session can come back: {sorted(file.name for file in saved.iterdir())}", 60)

    def records():
        """The row in the list for each conversation that runs. It stays, although each new wrapper has an ID of its own."""
        rows = me.get("/v1/tasks")
        return sorted((c["id"], *sorted(t["id"] for t in rows if c["session"] in (t.get("session_id"), t["id"].removeprefix("session-")))) for c in home.clients())
    was, busy = records(), me.client(every[3])["id"]
    home.run("rex", "server", "stop")
    until(lambda: not home.clients(), "clients live on without Rex")
    home.stop("rex")
    typed = len(home.calls("prompt"))
    home.start_rex()
    began = time.monotonic()
    for tab in tabs:
        home.app.show(*tab)
    until(lambda: records() == was, lambda: f"these were there: {was}. These came back: {records()}. In front: {home.app.text()[-300:]}", 60)
    home.say(f"all are back after {time.monotonic() - began:.1f} s")
    me.has(*(Session(c["client"], None, c) for c in home.clients()))
    screen = me.open()
    listed = me.feed()["sessions"]
    home.check(len(listed) == 4, f"the list has {len(listed)} sessions, not four")
    screen.picture("after-rex")

    def told():
        return [call["conversation"] for call in home.calls("prompt")[typed:]]
    until(told, "nobody tells the interrupted session to go on", 30)
    time.sleep(3)
    home.check(told() == [busy], f"only {busy} was interrupted, once, and these are told to go on: {told()}")
    me.all_well()


@journey("approvals.off", "limit.wait", "limit.switch", "sessions.reopen", limit=290)
def other_sessions(home):
    """One session has no automatic approvals, one waits at its limit, one has a program in the background, and one is over. After the
    update there is a second login, and both sessions that need it go on with it."""
    home.approvals("auto")
    home.plan(**{
        "Clean up": [["run", "rm -rf build", "Remove the old build"], ["say", "Cleaned."], ["wait"]],
        "Fix the upload": [["work", 1], ["say", "The retry starts too early."], ["limit", "five", 7200]],
        "Serve the page": [["shell", "nohup sleep 900 >/dev/null 2>&1 & echo $!"], ["say", "It runs."], ["wait"]],
        "Say goodbye": [["say", "Goodbye."], ["wait"]]})
    me = Person(home, clients=("claude",), moves=True)
    mine = me.session("mine", "Clean up", "claude", "--approvals", "off")
    server = me.session("server", "Serve the page")
    # One that ends in the person's own terminal leaves the list, in both versions. One that Vapor started stays there as closed.
    me.act_old("/v1/dispatch", prompt="Say goodbye", cwd=str(home.root / "work"), provider="claude")
    over = Session("over", None, home.client("Say goodbye", 40))
    talk = me.client(over)["id"]
    # 0.7.85 writes the title on its tab within half a minute. Without that, the new version calls it `say-goodbye` (finding 39).
    until(lambda: '"Say goodbye"' in json.dumps(home.app.tree()), "0.7.85 doesn't write the title on the tab", 45)
    server_pid = int(until(lambda: ended(home, server), "the program in the background doesn't start")[0][1])
    me.over(over)
    full = me.session("full", "Fix the upload")
    until(lambda: (me.client(full) or {}).get("state") == "limit", "it reaches no limit")
    screen = me.update()
    screen.sees("Waiting for you to approve a command", "Open")
    screen.picture("other-sessions")
    home.picture("feed", json.dumps(me.feed(), indent=1))
    me.has(mine, server, full)
    judged = [call for call in home.calls("manager turn") if "whether Vapor approves a coding agent" in call["prompt"]]
    home.check(not judged, "a judge looked at the request of a session with approvals off")
    screen.tap("Open")
    home.front("rm -rf build")
    home.app.key("enter")
    mine.tab.sees("Cleaned.")
    me.moved(mine, server)
    os.kill(server_pid, 0)  # It would fail if the program were gone.

    me.has(full)
    second_login(home)
    full = goes_on(home, full, "Fix the upload")
    # The next prompt of this one meets the same limit. It goes on, too, and still has no automatic approvals.
    mine.tab.type("Paint the wall")
    mine.tab.key("enter")
    mine = goes_on(home, mine, "Paint the wall")
    until(lambda: me.client(mine)["state"] == "idle", "“mine” doesn't end its turn", 30)
    home.tell(mine.id, "steps", steps=[["run", "rm -rf dist", "Remove the old files"], ["say", "The files are gone."], ["wait"]])
    screen.sees("rm -rf dist", "Allow once")
    screen.tap("Allow once")
    mine.tab.sees("The files are gone.")
    home.check(not [call for call in home.calls("manager turn") if "whether Vapor approves a coding agent" in call["prompt"]], "a judge looked at the request of a session with approvals off")
    screen.key("ctrl+f")
    screen.tap("closed in the last 7 days")
    screen.sees("Say goodbye")
    screen.picture("closed")
    screen.tap("Say goodbye")
    until(lambda: any(c["id"] == talk for c in home.clients()), "the closed session doesn't come back", 30)
    me.has(mine, server, full)
    me.all_well()


@journey("sessions.count", limit=290)
def real_service(home):
    """The same with the machine's own launchd or systemd, on the port that everybody uses. At the end the service goes back by itself."""
    home.approvals("off")
    home.plan(**{"Write the text": [["work", 60, "Writing"], ["say", "Here is the text."], ["wait"]], "Say hello": [["say", "Hello."], ["wait"]]})
    me = Person(home, clients=("claude", "codex"), system=True, moves=True)
    try:
        every = [me.session("writer", "Write the text"), me.session("idle", "Say hello", "codex")]
        screen = me.update()
        me.has(*every)
        screen.picture("updated")
        screen.end()
        said = home.run("vapor", "doctor").stdout
        home.picture("doctor", said)
        home.check(f"Vapor {me.new} is running" in said, f"`vapor doctor` says {said}")
        me.go_back()
        me.has(*every)
        me.update()
        me.has(*every)
        me.starts_over(*every)
        me.all_well()
    finally:
        home.run("vapor", "daemon", "stop")


@journey("queue.answer-once", "queue.person-answers", limit=290)
def questions(home):
    """Questions asked before the update are answered after it, and the session gets each answer once, also when it no longer waits."""
    home.approvals("off")
    me = Person(home)
    end = time.time() + 120
    home.plan(**{
        "Paint the door": [["ask", "Which colour?", ["crimson", "azure"]], ["say", "Nobody answered."], ["wait"]],
        "Hang the door": [["ask", "Which side?", ["hinge left", "hinge right"], ["--no-wait"]], ["say", "Asked for the side."], ["wait"]],
        "Order the window": [["ask", "Which size?", ["narrow", "wide"], ["--no-wait", "--expires-at", date(120)]], ["say", "Asked for the size."], ["wait"]]})
    painter = me.session("painter", "Paint the door")
    hanger = me.session("hanger", "Hang the door", "codex")
    buyer = me.session("buyer", "Order the window", "agy")
    until(lambda: ended(home, hanger) and ended(home, buyer), "the two questions that don't wait aren't asked")
    screen = me.update()
    code, words = until(lambda: ended(home, painter), "`vapor ask` still waits for the daemon that is gone", 40)[0]
    home.check(code != 0 and "vapord" in words, f"the `vapor ask` that waited ended with {code}: {words}")
    # An agent that reads this asks again.
    home.tell(painter.id, "steps", steps=[["ask", "Which colour?", ["crimson", "azure"]], ["say", "The door is painted."], ["wait"]])
    screen.sees("Which colour?", "crimson", "Which side?", "Which size?")
    time.sleep(2)  # The second `vapor ask` has asked by then.
    screen.picture("three-questions")
    screen.tap("crimson")
    screen.misses("Which colour?", cols=54)
    code, words = until(lambda: ended(home, painter)[1:], "the answer didn't reach `vapor ask`")[0]
    home.check(code == 0 and "crimson" in words, f"`vapor ask` ended with {code}: {words}")
    painter.tab.sees("The door is painted.")
    screen.sees("Which side?", "hinge left")
    screen.tap("hinge left")
    screen.misses("Which side?", cols=54)
    # Right after an update that took 11 to 15 seconds on every machine.
    typed = until(lambda: prompts(home, hanger)[1:], "the session that doesn't wait didn't hear of its answer", 45)[0]
    home.check("Which side?" in typed and "hinge left" in typed, f"the session got: {typed}")
    screen.sees("Which size?")
    until(lambda: not me.feed()["needs"], "a question whose time is over stays in the queue", within=max(1, end - time.time()) + 40)
    screen.misses("Which size?", cols=54)

    # Two programs of one session ask the same. The person sees one question, and both get the answer.
    lamp = "vapor ask 'Which lamp?' --choice brass --choice glass"
    home.tell(buyer.id, "steps", steps=[["shell", f"{lamp} >first & {lamp}; wait; cat first"], ["say", "The lamp is ordered."], ["wait"]])
    screen.sees("Which lamp?", "glass")
    time.sleep(3)  # The second one has asked by then.
    home.check(len(me.feed()["needs"]) == 1, f"one question of two programs, and the queue has {[n['text'] for n in me.feed()['needs']]}")
    screen.tap("glass")
    screen.misses("Which lamp?", cols=54)
    code, words = until(lambda: ended(home, buyer)[1:], "the answer didn't reach both programs")[0]
    home.check(code == 0 and re.findall('"value": "(.*?)"', words) == ["glass"] * 2 and len(set(re.findall('"id": "(.*?)"', words))) == 1,
               f"the two `vapor ask` ended with {code}: {words}")

    home.tell(hanger.id, "steps", steps=[["ask", "Which handle?", ["brass", "steel"], ["--no-wait"]], ["say", "Asked for the handle."], ["wait"]])
    screen.sees("Which handle?")
    screen.end()
    me.go_back()
    asked = json.loads(home.vapor("notification", "ls"))["notifications"]
    home.check([n["title"] for n in asked] == ["Which handle?"], f"after the way back the queue has {[n['title'] for n in asked]}")
    home.vapor("notification", "answer", asked[0]["id"], "--choose", "brass")
    me.update()
    home.check(not me.feed()["needs"], f"after the second update the queue has {[n['text'] for n in me.feed()['needs']]}")
    me.has(painter, hanger, buyer)
    home.say("typed into the session that asked for the handle:", prompts(home, hanger)[2:])
    for session, most in ((painter, 1), (hanger, 3), (buyer, 1)):
        home.check(len(prompts(home, session)) <= most, f"{session.name} got too much: {prompts(home, session)}")
    me.all_well()


@journey("queue.answer-once", "approvals.off", limit=290)
def requests(home):
    """Permission requests of all three clients. 0.7.85 offers no answer in its queue, so a request from before the update is answered
    in its pane. Once a session runs the new version, the new screen answers it, also after the way back and a second update."""
    home.approvals("off")
    me = Person(home, moves=True)
    home.plan(**{f"Remove {client}": [["run", f"rm -rf {client}-build", "Start from nothing"], ["work", 1], ["say", "Removed."], ["wait"]] for client in ("claude", "codex", "agy")})
    sessions = [me.session(client, f"Remove {client}", client) for client in ("claude", "codex", "agy")]
    asked = json.loads(until(lambda: (said := home.vapor("notification", "ls")).count("approve a command") >= 3 and said, "the old queue doesn't have all three", 30))
    home.picture("asked-in-the-old-version", json.dumps(asked, indent=1))
    screen = me.update()
    screen.sees("Waiting for you to approve a command", "Open")
    screen.picture("three-requests")
    for _ in sessions:
        screen.tap("Open")
        front = home.front("rm -rf")
        client = next(c for c in ("claude", "codex", "agy") if f"rm -rf {c}-build" in front)
        home.app.key("esc" if client == "codex" else "enter")
        session = sessions[("claude", "codex", "agy").index(client)]
        got = until(lambda: answers(home, session), f"the answer in the pane didn't reach {client}")
        home.check(len(got) == 1 and got[0].startswith("Yes") == (client != "codex"), f"{client} got {got}")
        # While it waits, the queue and the list write this, and no row is too narrow for it.
        until(lambda: f"! {client}" not in screen.text(54), lambda: f"{client} is answered, and the screen still says {screen.text(54)[:400]}")

    me.moved(*sessions)
    before = {s.name: len(answers(home, s)) for s in sessions}
    for session, answer in zip(sessions, ("Allow once", "Reject", "Allow once")):
        home.tell(session.id, "steps", steps=[["run", f"rm -rf {session.name}-dist", "Start from nothing"], ["say", "The next one is done."], ["wait"]])
        screen.sees(f"rm -rf {session.name}-dist", answer)
        screen.picture(f"in-the-queue-{session.name}")
        screen.tap(answer)
        got = until(lambda: answers(home, session)[before[session.name]:], f"“{answer}” didn't reach {session.name}")
        home.check(len(got) == 1 and got[0].startswith("Yes") == (answer == "Allow once"), f"{session.name} should get “{answer}” and got {got}")
        screen.misses(f"rm -rf {session.name}-dist", cols=54)
    me.has(*sessions)

    asks = sessions[2]
    home.tell(asks.id, "steps", steps=[["run", "rm -rf cache", "Start from nothing"], ["say", "The cache is gone."], ["wait"]])
    screen.sees("rm -rf cache", "Allow once")
    screen.end()
    me.go_back()
    asked = json.loads(home.vapor("notification", "ls"))["notifications"]
    home.picture("asked-after-the-way-back", json.dumps(asked, indent=1))
    home.check(len(asked) == 1, f"after the way back the queue has {len(asked)} requests")
    screen = me.update()
    screen.sees("rm -rf cache", "Allow once")
    screen.tap("Allow once")
    asks.tab.sees("The cache is gone.")
    home.check([len(answers(home, s)) for s in sessions] == [2, 2, 3], f"a session got an answer twice: {[(s.name, answers(home, s)) for s in sessions]}")
    me.has(*sessions)
    me.all_well()


CONFIG = """# How I like it
[colours]
mode = "auto"  # not this one

[update]
# New versions come at night.
mode = "auto"   # I like new things

[more]
mode = "auto"
"""


@journey("settings.on", "usage.login", "usage.actions", limit=290)
def settings(home):
    """A pause from the old release, summaries, the default, and both files with settings stay as the person left them, there and back."""
    home.approvals("review")
    config, approvals = (home.root / ".config/vapor" / name for name in ("config.toml", "approvals.json"))
    config.write_text(CONFIG)
    files = config.read_bytes(), approvals.read_bytes()
    me = Person(home)
    bea = home.login("claude", "bea@example.com", ".claude-bea")
    home.vapor("harness", "add", "--id", "claude:bea", "--label", "Bea", "--email", "bea@example.com", "--provider", "claude", "--config-dir", str(bea))
    # Only this old version can create the pause.
    home.vapor("harness", "hold", "claude:bea", "--reason", "Kept for the talk")
    me.act_old("/v1/history/auto-summaries", action="on", source="claude", daily_fuel=20, turn_fuel=1)
    waits = home.vapor("notification", "ls")
    home.check(waits.startswith('{"needs_you":0'), f"nothing waits, and `vapor notification ls` begins with {waits[:60]}")
    screen = me.update()

    def kept():
        """What the new screen says about the person's choices."""
        feed = me.feed()
        return {"default": feed["choices"]["default"], "quality": feed["settings"]["quality"]["value"], **{row["setting"]: row["on"] for row in feed["settings"]["rows"]},
                **{login["id"]: login["state"] for login in feed["usage"]["logins"]}}
    until(lambda: all(kept()[login]["is"] != "unknown" for login in kept() if ":" in login), lambda: f"a login was never read: {kept()}", 60)
    first = kept()
    home.say("after the update:", first)
    home.check(first["claude:bea"]["is"] == "on_hold" and first["claude:bea"]["reason"] == "Kept for the talk", f"Bea's hold is {first['claude:bea']}")
    home.check(len([login for login in first if ":" in login]) == 4, f"the logins are {list(first)}")
    home.check(first["summarize-sessions"] and not first["approve-permissions"], "summaries were on and approvals off")
    home.check((config.read_bytes(), approvals.read_bytes()) == files, "the update changed a file with settings")
    screen.picture("settings")

    for setting in ("claim-resets", "summarize-sessions", "other-clients"):
        home.vapor("settings", setting, "off")
    home.vapor("settings", "model-quality", "balanced")
    home.act(do="login", id="claude:bea", act="resume")
    # What was read during a hold no longer counts. The next round comes within three minutes, and the row offers “Read again”.
    home.act(do="login", id="claude:bea", act="read_again")
    for edit in (dict(kind="model", client="codex", model="astra", effort="high", ultra=False),
                 dict(kind="home", client="codex")):
        home.act(do="change_default", revision=me.feed()["choices"]["personal"]["revision"], edit=edit)
    until(lambda: kept()["claude:bea"]["is"] == "ready", lambda: f"Bea did not resume: {kept()}", 30)
    mine = kept()
    home.check(mine["default"]["target"] == {"model": "astra"}, f"Home starts with {mine['default']}")
    home.check(config.read_bytes().startswith(files[0]), "saving the default changed unrelated settings")
    files = config.read_bytes(), files[1]
    home.say("under the new version:", mine)
    screen.end()
    me.go_back()
    was = {login["id"]: login for login in me.get("/v1/snapshot")["accounts"]}
    home.picture("logins-in-the-old-version", json.dumps(was, indent=1))
    home.check(was["claude:bea"]["readiness"] == "ready", "going back paused Bea again")
    home.say("config.toml after the way back:", [line for line in config.read_text().splitlines() if line not in CONFIG.splitlines()])
    me.update()
    until(lambda: {**kept(), "other-clients": False} == mine, lambda: f"after the second update it is {kept()} and was {mine}", 60)
    home.check(not kept()["other-clients"], "a session may go on with another client again, although the person had turned that off")
    home.check((config.read_bytes(), approvals.read_bytes()) == files, f"a file with settings isn't what it was: {config.read_text()}")
    me.all_well()


DAY = 86400


def project(home):
    """The Git project that the missions are for, as the flags that name it."""
    door = home.root / "src/door"
    if not door.exists():
        door.mkdir(parents=True)
        home.run("git", "init", "-q", door)
    return "--cwd", str(door), "--project", "door"


def old_missions(home):
    """One mission of each kind, made by 0.7.85. Returns when “cake” goes on."""
    cake = int(time.time()) + 3 * DAY
    for name, brief, *flags in (
            ("links", "Check the links", "--every", str(DAY)),
            ("cake", "Order the cake", "--at", str(cake)),
            ("paint", "Paint the door"),
            ("bell", "Fix the bell", "--event", "door-painted"),
            ("news", "Post the news to Vapor Forum", "--every", str(DAY)),
            ("photos", "Sort the photos", "--every", str(DAY), "--spare-reserve", "5", "--within-reset", "3600"),
            ("plants", "Water the plants", "--every", str(DAY)),
            ("tax", "Do the taxes", "--every", str(DAY))):
        home.vapor("mission", "create", name, brief, *project(home), *flags)
    home.vapor("mission", "pause", "plants")
    home.vapor("mission", "end", "tax")
    return cake


def now_missions(me):
    """The missions on the new screen: {name: (state, line under it, everything)}."""
    return {m["id"]: (m["state"] if isinstance(m["state"], str) else next(iter(m["state"])), m.get("status", ""), m) for m in me.feed()["missions"]}


def came_over(me, cake):
    """Each old mission is there once. One with a date goes on, and every other one waits for the person, who hears why."""
    home, now, found = me.home, time.time(), now_missions(me)
    home.picture("missions-after-the-update", json.dumps([list(found.values()), me.feed()["needs"]], indent=1))
    for name, words in (("paint", "It had no next date"), ("bell", "It had no next date"), ("news", "names Vapor Forum"), ("photos", "does not check for spare capacity"), ("plants", "")):
        state, line, _ = found[name]
        home.check(state == "paused" and words in line, f"“{name}” is {state} with “{line}”, not paused with “{words}”")
    state, _, links = found["links"]
    home.check(state == "resting" and now < links["next_check"] <= now + DAY, f"“links” is {links}")
    home.check(found["cake"][0] == "resting" and found["cake"][2]["next_check"] == cake, f"“cake” is {found['cake']}, and should go on at {cake}")
    home.check("tax" not in found or found["tax"][0] == "archived", f"“tax” had ended and is {found.get('tax')}")
    needs = json.dumps(me.feed()["needs"])
    home.check("3 missions wait for you to resume them" in needs and "A mission lost its usage limits" in needs, f"the queue doesn't name the missions that wait: {needs}")
    for name, (_, _, mission) in found.items():
        lines = [json.dumps(line, sort_keys=True) for line in mission.get("log") or []]
        home.check(len(lines) == len(set(lines)), f"the log of “{name}” has a line twice: {lines}")


@journey("missions.list", "missions.wait", "missions.stop", limit=290)
def missions(home):
    """Missions come over once, and what the old version does with them later counts, but starts nothing."""
    home.approvals("off")
    me = Person(home)
    cake = old_missions(home)
    screen = me.update()
    came_over(me, cake)
    screen.picture("missions")
    screen.end()

    me.go_back()
    old = {m["id"]: m for m in json.loads(home.vapor("mission", "list", "--json"))["missions"]}
    states = {name: m["status"] for name, m in old.items()}
    home.check(states == {**dict.fromkeys(("links", "cake", "paint", "bell", "news", "photos", "plants"), "paused"), "tax": "ended"}, f"after the way back the missions are {states}")
    home.vapor("mission", "end", "links")
    home.vapor("mission", "resume", "cake")
    home.vapor("mission", "edit", "paint", "--brief-stdin", text=json.dumps({**old["paint"]["brief"], "instructions": "Paint the door twice"}))

    screen = me.update()
    found, needs = now_missions(me), me.feed()["needs"]
    home.picture("missions-after-the-second-update", json.dumps([list(found.values()), needs], indent=1))
    home.check("links" not in found or found["links"][0] == "archived", f"“links” ended in the old version and is {found.get('links')}")
    home.check(found["cake"][0] == "paused" and "imported mission resumed" in found["cake"][1], f"“cake” was resumed in the old version and is {found['cake']}")
    home.check(found["paint"][0] == "paused" and found["paint"][2]["brief"] == "Paint the door", f"“paint” is {found['paint']}")
    asks = [need for need in needs if "imported mission" in json.dumps(need)]
    home.check(len(asks) == 2, f"two missions changed in the old version, and the queue names {len(asks)} of them")
    screen.picture("missions-again")
    ran = home.calls("manager turn") + home.calls("prompt")
    home.check(not ran, f"a mission started by itself: {ran[:2]}")
    home.act(do="mission", id="cake", act="resume")
    until(lambda: now_missions(me)["cake"][0] == "resting", lambda: f"a resumed mission is {now_missions(me)['cake']}")

    # The first hour: a new mission starts, pauses, and ends as the person says.
    screen.type("Keep the suite green")
    screen.key("tab")
    screen.tap("Mission")
    screen.key("tab", "enter")
    screen.sees("2 active", "Keep the suite green")
    new = next(name for name, (_, _, mission) in now_missions(me).items() if mission["title"] == "Keep the suite green")
    until(lambda: home.calls("manager turn"), "no manager looks at the new mission", 90)
    home.act(do="mission", id=new, act="pause")
    until(lambda: now_missions(me)[new][0] == "paused", lambda: f"after “Pause” it is {now_missions(me)[new]}")
    screen.picture("a-new-mission")
    home.act(do="mission", id=new, act="archive")
    until(lambda: new not in now_missions(me) or now_missions(me)[new][0] == "archived", lambda: f"after “Archive” it is {now_missions(me)[new]}")
    others = [call["prompt"][:200] for call in home.calls("manager turn") if not any(title in call["prompt"] for title in ("Keep the suite green", "Order the cake"))]
    home.check(not others, f"a manager looked at a mission from the old version that nobody resumed: {others[:1]}")
    me.all_well()


def checkpoint(result, wake='{"kind": "manual"}'):
    """The command that ends a mission's pass in 0.7.85."""
    return """python3 -I -c 'import json, os, sys
print(json.dumps({"run_id": os.environ["VAPOR_TASK_ID"], "result": "%s", "goals": [], "next_wake": %s}))' | vapor mission checkpoint --json-stdin""" % (result, wake)


def its_pass(home, name, brief, *flags):
    """Makes a mission in 0.7.85 and starts its first session. Returns the client in it."""
    home.vapor("mission", "create", name, brief, *project(home), "--every", str(DAY), *flags)
    home.vapor("mission", "wake", name)
    return until(lambda: next((call["pid"] for call in home.calls("prompt") if f"Mission: {brief}" in call["prompt"]), None),
                 lambda: f"no session starts for “{name}”: {home.vapor('mission', 'passes', name)}", 60)


def asks(question, *choices, result):
    """The same for a pass that needs the person's answer to go on."""
    return " ".join([f"vapor ask --no-wait '{question}'", *(f"--choice {choice}" for choice in choices), "|", checkpoint(result, 'json.load(sys.stdin)["mission_next_wake"]')])


@journey("missions.list", "queue.answer-once", limit=290)
def missions_at_work(home):
    """During the update, two missions have a session at work, and two wait for an answer. Each result and each answer arrives once,
    whichever version it comes to."""
    home.approvals("off")
    home.plan(**{
        "Paint the gate": [["shell", asks("Which colour?", "crimson", "azure", result="The gate is sanded.")], ["say", "Asked for the colour."], ["wait"]],
        "Build the fence": [["shell", asks("Which wood?", "birch", "cedar", result="The posts stand.")], ["say", "Asked for the wood."], ["wait"]],
        "Write the page": [["work", 280, "Writing"]],
        "Mend the roof": [["work", 280, "Mending"]]})
    home.set("manager", [{"when": "crimson", "status": "The gate gets its colour.", "next_check": 3600, "done": False, "actions": []}])
    me = Person(home)

    def ran(pid):
        return [(call["code"], call["text"]) for call in home.calls("program ended") if call["pid"] == pid]

    def goes_on(pid, *steps):
        home.tell(next(c["session"] for c in home.clients() if c["pid"] == pid), "steps", steps=[*steps, ["say", "Done with it."], ["wait"]])

    def lines(name, words):
        return [line for line in now_missions(me)[name][2]["log"] if words in json.dumps(line)]
    for name, brief in (("gate", "Paint the gate"), ("fence", "Build the fence")):
        asker = its_pass(home, name, brief)
        code, words = until(lambda: ran(asker), f"“{name}” asks nothing", 30)[0]
        home.check(code == 0, f"the pass of “{name}” couldn't end: {words}")
    page, roof = its_pass(home, "page", "Write the page"), its_pass(home, "roof", "Mend the roof")

    screen = me.update()
    found = now_missions(me)
    home.picture("missions-after-the-update", json.dumps([list(found.values()), me.feed()["needs"]], indent=1))
    for name in ("page", "roof"):
        home.check(found[name][2]["workers"] and "goes on as w1" in json.dumps(found[name][2]), f"the session at work isn't the mission's worker: {found[name]}")
    screen.sees("Which colour?", "crimson", "Which wood?")
    screen.picture("missions-at-work")
    screen.tap("crimson")
    screen.misses("Which colour?", cols=54)
    until(lambda: lines("gate", "crimson"), lambda: f"the answer isn't in the mission's log: {now_missions(me)['gate']}")
    until(lambda: any("crimson" in call["prompt"] for call in home.calls("manager turn")), "no manager hears of the answer", 60)
    goes_on(page, ["shell", "echo '{}' | vapor mission checkpoint --json-stdin"], ["shell", "vapor mission log --result 'The page is written.'"])
    _, words = until(lambda: ran(page), "the session at work doesn't go on", 30)[0]
    home.check("vapor mission log --result" in words, f"the old command doesn't name the new one: {words}")
    until(lambda: ran(page)[1:], "the result isn't written")
    until(lambda: lines("page", "The page is written."), lambda: f"the result isn't in the log: {now_missions(me)['page']}")
    screen.end()

    me.go_back()
    asked = json.loads(home.vapor("notification", "ls"))["notifications"]
    home.say("after the way back the queue has:", [n["title"] for n in asked])
    wood = [n["id"] for n in asked if n["title"] == "Which wood?"]
    home.check(len(wood) == 1 and "Which colour?" not in json.dumps(asked), f"after the way back the queue has {[n['title'] for n in asked]}")
    home.vapor("notification", "answer", wood[0], "--choose", "birch")
    goes_on(roof, ["shell", checkpoint("The roof is tight.")])
    code, words = until(lambda: ran(roof), "the session at work doesn't go on in the old version", 30)[0]
    home.check(code == 0, f"the pass of “roof” couldn't end in the old version: {words}")

    screen = me.update()
    until(lambda: lines("fence", "birch") and lines("roof", "The roof is tight."),
          lambda: f"the logs miss the answer or the result from the old version: {now_missions(me)['fence']} {now_missions(me)['roof']}")
    time.sleep(5)
    home.picture("missions-in-the-end", json.dumps([list(now_missions(me).values()), me.feed()["needs"]], indent=1))
    for name, words in (("gate", "The gate is sanded."), ("gate", "Answer: crimson"), ("fence", "The posts stand."), ("fence", "Answer: birch"),
                        ("page", "The page is written."), ("roof", "The roof is tight.")):
        home.check(len(lines(name, words)) == 1, f"“{words}” stands in the log of “{name}” {len(lines(name, words))} times")
    state, line, _ = now_missions(me)["roof"]
    home.check(state == "paused" and "imported mission" in line, f"a mission whose session ended in the old version is {state} with “{line}”")
    home.check("brief changed" not in line, f"nobody changed the brief of this mission, and Vapor says: {line}")
    passes = [call["prompt"][:40] for call in home.calls("prompt") if "Mission: " in call["prompt"]]
    home.check(len(passes) == 4, f"four missions had one session each, and these started: {passes}")
    screen.picture("missions-in-the-end")
    me.all_well()


@journey("limit.switch", limit=290)
def spare_usage(home):
    """A mission of 0.7.85 that may use only what would be left over has a session at work. The new version has no such limit, so the
    mission waits for the person. Its session goes on with another login at its limit. Its old program asks the new daemon for that."""
    home.approvals("off")
    home.plan(**{"Sort the photos": [["work", 280, "Sorting"]]})
    me = Person(home, clients=("claude",))
    me.forecasts()
    second_login(home)
    pid = its_pass(home, "photos", "Sort the photos", "--spare-reserve", "1", "--within-reset", str(7 * DAY))
    photos = Session("photos", None, next(c for c in home.clients() if c["pid"] == pid))
    first = me.client(photos)["login"]
    me.update()
    state, line, mission = now_missions(me)["photos"]
    home.check(state == "paused" and mission["workers"], f"“photos” is {state} with “{line}”, and its sessions are {mission['workers']}")
    home.check(program(photos.wrapper) == me.old, "a session at work moved into the new program")
    home.tell(photos.id, "steps", steps=[["limit", "five", 7200]])
    goes_on(home, photos, "Sort the photos", {"ana@example.com": "bea@example.com", "bea@example.com": "ana@example.com"}[first])
    home.check(program(photos.wrapper) == me.old, "a session at its limit moved into the new program")
    me.all_well()


@journey("missions.reserve", limit=200)
def last_tenth(home):
    """The last tenth of the last login is for managers while a mission is active. A session that still runs 0.7.85 doesn't know that,
    so the new daemon keeps a message for it until another login has room. Then the session gets it once."""
    me = Person(home, clients=("claude",), week=93)
    home.vapor("mission", "create", "cake", "Order the cake", *project(home), "--at", str(int(time.time()) + 3 * DAY))
    late = me.session("late", "Paint the door")  # It looks for a new program after a minute, so the rest happens within that.
    me.update()
    home.check(now_missions(me)["cake"][0] == "resting", f"the mission isn't active: {now_missions(me)['cake']}")
    until(lambda: [a["usage"]["weekly"]["used"] for a in me.get("/v1/snapshot")["accounts"]] == [9300], "the new daemon doesn't know what is left")
    home.vapor("msg", "send", late.id, "Paint it blue", "--mode", "main")
    home.check(not comes(lambda: prompts(home, late)[1:], 12), f"a message started a turn on the last tenth: {prompts(home, late)[1:]}")
    home.check(program(late.wrapper) == me.old, "the session moved before this was over, so nothing is proven about its old program")
    second_login(home)
    until(lambda: prompts(home, late)[1:], "another login has room, and the message doesn't arrive", 60)
    home.say(f"it arrived in version {program(late.wrapper)}:", prompts(home, late)[1])
    time.sleep(5)
    home.check(len(prompts(home, late)) == 2 and "Paint it blue" in prompts(home, late)[1], f"the message should arrive once: {prompts(home, late)}")
    me.has(late)
    me.all_well()


@journey("land.commit", limit=290)
def pull_requests(home):
    """Pull requests that sessions handed over are watched there and back. Each failed check and each merge is told once."""
    home.approvals("off")
    me = Person(home)

    def pull(number, commit, result, state="OPEN"):
        with gh.pulls(home.x) as all:
            all[number] = {**all.get(number, {}), "state": state, "sha": commit * 40, "checks": [{"name": "Required", "result": result, "run": int(number)}]}

    def is_now(number):
        with gh.pulls(home.x) as all:
            return all[number]["state"]

    def land(session, number, *flags, commit="a"):
        pull(number, commit, "pending")
        before = len(ended(home, session))
        home.tell(session.id, "steps", steps=[["shell", " ".join(["vapor", "land", number, "--repo", "acme/door", *flags])], ["say", f"Handed over {number}."], ["wait"]])
        code, words = until(lambda: ended(home, session)[before:], f"`vapor land {number}` doesn't end")[0]
        home.check(code == 0, f"`vapor land {number}` ended with {code}: {words}")

    def told(session, words):
        return [line for line in prompts(home, session) if words in line]

    def fails(session, number, commit, then):
        """Its check fails, the session hears of it, and pushes the next commit."""
        pull(number, commit, "fail")
        until(lambda: told(session, f"acme/door#{number} at commit {commit * 7}"), f"{session.name} doesn't hear that the check of #{number} failed", 90)
        pull(number, then, "pending")

    def merges(session, number, commit):
        pull(number, commit, "pass")
        until(lambda: is_now(number) == "MERGED", f"#{number} isn't merged", 90)
        until(lambda: told(session, f"acme/door#{number} merged"), f"{session.name} doesn't hear that #{number} is merged", 90)

    home.plan(**{"Say hello": [["say", "Hello."], ["wait"]]})
    painter, buyer, hanger = (me.session(name, "Say hello", client) for name, client in (("painter", "claude"), ("buyer", "codex"), ("hanger", "agy")))
    # 0.7.85 requested a merge without a flag. The update preserves that watch.
    land(painter, "12")
    land(buyer, "13", "--no-merge")
    screen = me.update()
    fails(painter, "12", "a", then="b")
    # The old request had no reviewed destination or commit. The watch
    # survived the update, and the new commit needs an explicit request.
    land(painter, "12", "--merge", "--head", "b" * 40, "--base", "main", commit="b")
    merges(painter, "12", "b")
    pull("13", "a", "pass")
    land(hanger, "14", "--merge")
    screen.end()
    me.go_back()
    merges(hanger, "14", "a")
    home.check(is_now("13") == "OPEN", "#13 was merged, and nobody asked for that")
    pull("13", "a", "pass", state="MERGED")
    until(lambda: told(buyer, "acme/door#13 merged"), "buyer doesn't hear that somebody merged #13", 90)
    me.update()
    time.sleep(10)
    lines = {session.name: prompts(home, session)[1:] for session in (painter, buyer, hanger)}
    home.say("typed:", lines)
    home.check([len(lines[name]) for name in ("painter", "buyer", "hanger")] == [2, 1, 1], f"not every line came once: {lines}")
    me.all_well()
