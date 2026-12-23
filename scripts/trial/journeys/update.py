# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The update from 0.7.85, the way back, and what can go wrong on the way."""
import json, os, time

import gh
from home import until
from journeys import journey
from update import Person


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


@journey("sessions.count", limit=290)
def sessions_go_on(home):
    """Sessions that work, wait, and are idle go on through the update, the way back, and a second update."""
    home.approvals("off")
    home.plan(**{
        "Write the text": [["work", 60, "Writing"], ["say", "Here is the text."], ["wait"]],
        "Clean up": [["run", "rm -rf build", "Remove the old build"], ["work", 1], ["say", "Cleaned."], ["wait"]],
        "Say hello": [["say", "Hello."], ["wait"]]})
    me = Person(home)
    writer = me.session("writer", "Write the text")
    asks = me.session("asks", "Clean up")
    idle = [me.session(client, "Say hello", client) for client in ("codex", "agy")]
    every = [writer, asks, *idle]
    me.has(*every)
    screen = me.update()
    me.has(*every)
    screen.sees("Waiting for you to approve a command", "Open")
    screen.picture("updated")
    screen.tap("Open")
    home.front("rm -rf build")
    home.app.key("enter")
    asks.tab.sees("Cleaned.")
    me.moved(*idle)
    me.has(*every)
    screen.end()
    me.go_back()
    me.has(*every)
    me.update().picture("updated-again")
    me.has(*every)
    me.over(*every)
    me.all_well()


@journey("approvals.off", "limit.switch", "sessions.reopen", limit=290)
def other_sessions(home):
    """One session has no automatic approvals, one is at its limit, one has a program in the background, and one is over."""
    home.approvals("auto")
    home.plan(**{
        "Clean up": [["run", "rm -rf build", "Remove the old build"], ["say", "Cleaned."], ["wait"]],
        "Fix the upload": [["work", 1], ["say", "The retry starts too early."], ["limit", 7200]],
        "Serve the page": [["shell", "nohup sleep 900 >/dev/null 2>&1 & echo $!"], ["say", "It runs."], ["wait"]],
        "Say hello": [["say", "Hello."], ["wait"]]})
    me = Person(home, clients=("claude", "codex"))
    mine = me.session("mine", "Clean up", "claude", "--approvals", "off")
    server = me.session("server", "Serve the page")
    over = me.session("over", "Say hello")
    full = me.session("full", "Fix the upload", "codex")
    talk = me.client(over)["id"]
    server_pid = int(until(lambda: ended(home, server), "the program in the background doesn't start")[0][1])
    until(lambda: me.client(full)["state"] == "limit", "it reaches no limit")
    me.over(over)
    screen = me.update()
    screen.sees("Waiting for you to approve a command", "Open")
    screen.picture("other-sessions")
    home.picture("feed", json.dumps(me.feed(), indent=1))
    me.has(mine, server)
    judged = [call for call in home.calls("manager turn") if "whether Vapor approves a coding agent" in call["prompt"]]
    home.check(not judged, "a judge looked at the request of a session with approvals off")
    screen.tap("Open")
    home.front("rm -rf build")
    home.app.key("enter")
    mine.tab.sees("Cleaned.")
    me.moved(mine, server)
    os.kill(server_pid, 0)  # It would fail if the program were gone.
    ben = home.login("codex", "ben@example.com", ".codex-ben")
    home.vapor("harness", "add", "--provider", "codex", "--config-dir", str(ben), "--email", "ben@example.com")
    until(lambda: any(c["session"] == full.id and c["pid"] != full.pid for c in home.clients()), lambda: f"the session at its limit doesn't go on: {full.tab.text()[-300:]}", 60)
    full.tab.picture("goes-on")
    screen.key("ctrl+f")
    screen.sees("Closed")
    screen.picture("closed")
    screen.tap("Say hello")
    until(lambda: any(c["id"] == talk for c in home.clients()), "the closed session doesn't come back", 30)
    me.has(mine, server)
    me.all_well()


@journey("sessions.count", limit=290)
def real_service(home):
    """The same with the machine's own launchd or systemd, on the port that everybody uses."""
    home.approvals("off")
    home.plan(**{"Write the text": [["work", 60, "Writing"], ["say", "Here is the text."], ["wait"]], "Say hello": [["say", "Hello."], ["wait"]]})
    me = Person(home, clients=("claude", "codex"), system=True)
    try:
        every = [me.session("writer", "Write the text"), me.session("idle", "Say hello", "codex")]
        screen = me.update()
        me.has(*every)
        screen.picture("updated")
        screen.end()
        home.picture("doctor", home.run("vapor", "doctor").stdout)
        me.go_back()
        me.has(*every)
        me.update()
        me.has(*every)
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
    screen.misses("Which colour?")
    code, words = until(lambda: ended(home, painter)[1:], "the answer didn't reach `vapor ask`")[0]
    home.check(code == 0 and "crimson" in words, f"`vapor ask` ended with {code}: {words}")
    painter.tab.sees("The door is painted.")
    screen.sees("Which side?", "hinge left")
    screen.tap("hinge left")
    screen.misses("Which side?")
    typed = until(lambda: prompts(home, hanger)[1:], "the session that doesn't wait didn't hear of its answer")[0]
    home.check("Which side?" in typed and "hinge left" in typed, f"the session got: {typed}")
    screen.sees("Which size?")
    until(lambda: not me.feed()["needs"], "a question whose time is over stays in the queue", within=max(1, end - time.time()) + 40)
    screen.misses("Which size?")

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
    me = Person(home)
    home.plan(**{f"Remove {client}": [["run", f"rm -rf {client}-build", "Start from nothing"], ["work", 1], ["say", "Removed."], ["wait"]] for client in ("claude", "codex", "agy")})
    sessions = [me.session(client, f"Remove {client}", client) for client in ("claude", "codex", "agy")]
    asked = json.loads(until(lambda: (said := home.vapor("notification", "ls")).count("approve a command") >= 3 and said, "the old queue doesn't have all three", 30))
    home.picture("asked-in-the-old-version", json.dumps(asked, indent=1))
    screen = me.update()
    screen.sees("Waiting for you to approve a command", "Open")
    screen.picture("three-requests")
    for left in (2, 1, 0):
        screen.tap("Open")
        front = home.front("rm -rf")
        client = next(c for c in ("claude", "codex", "agy") if f"rm -rf {c}-build" in front)
        home.app.key("esc" if client == "codex" else "enter")
        session = sessions[("claude", "codex", "agy").index(client)]
        got = until(lambda: answers(home, session), f"the answer in the pane didn't reach {client}")
        home.check(len(got) == 1 and got[0].startswith("Yes") == (client != "codex"), f"{client} got {got}")
        until(lambda: screen.text().count("approve a command") <= 2 * left, lambda: f"answered, and the screen still says {screen.text()[:400]}")

    me.moved(*sessions)
    before = {s.name: len(answers(home, s)) for s in sessions}
    for session, answer in zip(sessions, ("Allow once", "Reject", "Allow once")):
        home.tell(session.id, "steps", steps=[["run", f"rm -rf {session.name}-dist", "Start from nothing"], ["say", "The next one is done."], ["wait"]])
        screen.sees(f"rm -rf {session.name}-dist", answer)
        screen.picture(f"in-the-queue-{session.name}")
        screen.tap(answer)
        got = until(lambda: answers(home, session)[before[session.name]:], f"“{answer}” didn't reach {session.name}")
        home.check(len(got) == 1 and got[0].startswith("Yes") == (answer == "Allow once"), f"{session.name} should get “{answer}” and got {got}")
        screen.misses(f"rm -rf {session.name}-dist")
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


@journey("usage.login", "usage.actions", limit=290)
def settings(home):
    """Holds, summaries, the default, and both files with settings stay as the person left them, there and back."""
    home.approvals("off")
    config, approvals = (home.root / ".config/vapor" / name for name in ("config.toml", "approvals.json"))
    config.write_text(CONFIG)
    files = config.read_bytes(), approvals.read_bytes()
    me = Person(home)
    bea = home.login("claude", "bea@example.com", ".claude-bea")
    home.vapor("harness", "add", "--id", "claude:bea", "--label", "Bea", "--email", "bea@example.com", "--provider", "claude", "--config-dir", str(bea))
    home.vapor("harness", "hold", "claude:bea", "--reason", "Kept for the talk")
    me.act_old("/v1/history/auto-summaries", action="on", source="claude", daily_fuel=20, turn_fuel=1)
    screen = me.update()

    def kept():
        """What the new screen says about the person's choices."""
        feed = me.feed()
        return {"summaries": feed["summaries"], "same client": feed["usage"].get("same_client", False), "default": feed["choices"]["default"],
                **{login["id"]: login["state"] for login in feed["usage"]["logins"]}}
    until(lambda: all(kept()[login]["is"] != "unknown" for login in kept() if ":" in login), lambda: f"a login was never read: {kept()}", 60)
    first = kept()
    home.say("after the update:", first)
    home.check(first["claude:bea"]["is"] == "on_hold" and first["claude:bea"]["reason"] == "Kept for the talk", f"Bea's hold is {first['claude:bea']}")
    home.check(len([login for login in first if ":" in login]) == 4, f"the logins are {list(first)[3:]}")
    home.check(first["summaries"] == "on", f"summaries were on and are {first['summaries']}")
    home.check((config.read_bytes(), approvals.read_bytes()) == files, "the update changed a file with settings")
    screen.picture("settings")

    codex, later = next(login for login in first if login.startswith("codex:")), int(time.time()) + 5 * 3600
    home.act(do="same_client", on=True)
    home.act(do="summaries", on=False)
    home.act(do="login", id="claude:bea", act="resume")
    # What was read during a hold no longer counts. The next round comes within three minutes, and the row offers “Read again”.
    home.act(do="login", id="claude:bea", act="read_again")
    home.act(do="login", id=codex, act={"hold": {"until": later}})
    home.act(do="set_default", choice={"target": {"model": "astra"}, "folder": str(home.root / "work"), "effort": "high"})
    until(lambda: kept()["claude:bea"]["is"] == "ready" and kept()[codex]["is"] == "on_hold", lambda: f"the two holds are {kept()}", 30)
    mine = kept()
    home.say("under the new version:", mine)
    screen.end()
    me.go_back()
    was = {login["id"]: login for login in me.get("/v1/snapshot")["accounts"]}
    home.picture("logins-in-the-old-version", json.dumps(was, indent=1))
    home.say("config.toml after the way back:", [line for line in config.read_text().splitlines() if line not in CONFIG.splitlines()])
    me.update()
    until(lambda: kept() == mine, lambda: f"after the second update it is {kept()} and was {mine}", 60)
    home.check((config.read_bytes(), approvals.read_bytes()) == files, f"a file with settings isn't what it was: {config.read_text()}")
    me.all_well()


DAY = 86400


def old_missions(home):
    """One mission of each kind, made by 0.7.85. Returns when “cake” goes on."""
    door, cake = home.root / "src/door", int(time.time()) + 3 * DAY
    door.mkdir(parents=True)
    home.run("git", "init", "-q", door)
    for name, brief, *flags in (
            ("links", "Check the links", "--every", str(DAY)),
            ("cake", "Order the cake", "--at", str(cake)),
            ("paint", "Paint the door"),
            ("bell", "Fix the bell", "--event", "door-painted"),
            ("news", "Post the news to Vapor Forum", "--every", str(DAY)),
            ("photos", "Sort the photos", "--every", str(DAY), "--spare-reserve", "5", "--within-reset", "3600"),
            ("plants", "Water the plants", "--every", str(DAY)),
            ("tax", "Do the taxes", "--every", str(DAY))):
        home.vapor("mission", "create", name, brief, "--cwd", str(door), "--project", "door", *flags)
    home.vapor("mission", "pause", "plants")
    home.vapor("mission", "end", "tax")
    return cake


def now_missions(me):
    """The missions on the new screen: {name: (state, line under it, everything)}."""
    return {m["id"]: (m["state"] if isinstance(m["state"], str) else next(iter(m["state"])), m.get("status", ""), m) for m in me.feed()["missions"]}


def came_over(me, cake):
    """Each old mission is there once. One with a date goes on, and every other one waits for the person."""
    home, now, found = me.home, time.time(), now_missions(me)
    home.picture("missions-after-the-update", json.dumps([list(found.values()), me.feed()["needs"]], indent=1))
    for name, words in (("paint", "It had no next date"), ("bell", "It had no next date"), ("news", "names Vapor Forum"), ("photos", "no longer checks for spare capacity"), ("plants", "")):
        state, line, _ = found[name]
        home.check(state == "paused" and words in line, f"“{name}” is {state} with “{line}”, not paused with “{words}”")
    state, _, links = found["links"]
    home.check(state == "resting" and now < links["next_check"] <= now + DAY, f"“links” is {links}")
    home.check(found["cake"][0] == "resting" and found["cake"][2]["next_check"] == cake, f"“cake” is {found['cake']}, and should go on at {cake}")
    home.check("tax" not in found or found["tax"][0] == "archived", f"“tax” had ended and is {found.get('tax')}")
    for name, (_, _, mission) in found.items():
        lines = [json.dumps(line, sort_keys=True) for line in mission.get("log") or []]
        home.check(len(lines) == len(set(lines)), f"the log of “{name}” has a line twice: {lines}")


@journey("missions.list", "missions.next-check", "missions.stop", limit=290)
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
    home.check(found["cake"][0] == "paused" and "resumed in the previous version" in found["cake"][1], f"“cake” was resumed in the old version and is {found['cake']}")
    home.check(found["paint"][0] == "paused" and found["paint"][2]["brief"] == "Paint the door", f"“paint” is {found['paint']}")
    asks = [need for need in needs if "previous version" in json.dumps(need)]
    home.check(len(asks) == 2, f"two missions changed in the old version, and the queue names {len(asks)} of them")
    screen.picture("missions-again")
    ran = home.calls("manager turn") + home.calls("prompt")
    home.check(not ran, f"a mission started by itself: {ran[:2]}")
    home.act(do="mission", id="cake", act="resume")
    until(lambda: now_missions(me)["cake"][0] == "resting", lambda: f"a resumed mission is {now_missions(me)['cake']}")
    me.all_well()


# What an agent runs at the end of its pass, when it needs the person's answer to go on.
ASKS = """vapor ask --no-wait 'Which colour?' --choice crimson --choice azure | python3 -I -c '
import json, os, sys
wake = json.load(sys.stdin)["notification"]["mission_next_wake"]
print(json.dumps({"run_id": os.environ["VAPOR_TASK_ID"], "result": "The gate is sanded.", "goals": [], "next_wake": wake}))' |
vapor mission checkpoint --json-stdin"""


@journey("missions.list", "queue.answer-once", limit=290)
def missions_at_work(home):
    """During the update, one mission's session works, and another mission waits for an answer. Its result and the answer arrive once."""
    home.approvals("off")
    home.plan(**{
        "Write the page": [["work", 280, "Writing"]],
        "Paint the gate": [["shell", ASKS], ["say", "Asked for the colour."], ["wait"]]})
    home.set("manager", [{"when": "crimson", "status": "The gate gets its colour.", "next_check": 3600, "done": False, "actions": []}])
    me = Person(home)
    door = home.root / "src/door"
    door.mkdir(parents=True)
    home.run("git", "init", "-q", door)

    def its_pass(name, brief):
        home.vapor("mission", "create", name, brief, "--cwd", str(door), "--project", "door", "--every", str(DAY))
        home.vapor("mission", "wake", name)
        return until(lambda: next((call["pid"] for call in home.calls("prompt") if f"Mission: {brief}" in call["prompt"]), None),
                     lambda: f"no session starts for “{name}”: {home.vapor('mission', 'passes', name)}", 90)

    def ran(pid):
        return [(call["code"], call["text"]) for call in home.calls("program ended") if call["pid"] == pid]
    gate = its_pass("gate", "Paint the gate")
    code, words = until(lambda: ran(gate), "the question isn't asked", 30)[0]
    home.check(code == 0, f"the pass of “gate” couldn't end: {words}")
    page = its_pass("page", "Write the page")

    screen = me.update()
    found = now_missions(me)
    home.picture("missions-after-the-update", json.dumps([list(found.values()), me.feed()["needs"]], indent=1))
    home.check(found["page"][2]["workers"] and "goes on as w1" in json.dumps(found["page"][2]), f"the session at work isn't the mission's worker: {found['page']}")
    screen.sees("Which colour?", "crimson")
    screen.picture("missions-at-work")
    screen.tap("crimson")
    screen.misses("Which colour?")

    def lines(name, words):
        return [line for line in now_missions(me)[name][2]["log"] if words in json.dumps(line)]
    until(lambda: lines("gate", "crimson"), lambda: f"the answer isn't in the mission's log: {now_missions(me)['gate']}")
    until(lambda: any("crimson" in call["prompt"] for call in home.calls("manager turn")), "no manager hears of the answer", 60)
    home.tell(next(c["session"] for c in home.clients() if c["pid"] == page), "steps", steps=[
        ["shell", "echo '{}' | vapor mission checkpoint --json-stdin"], ["shell", "vapor mission log --result 'The page is written.'"], ["say", "The page is done."], ["wait"]])
    _, words = until(lambda: ran(page), "the session at work doesn't go on", 30)[0]
    home.check("vapor mission log --result" in words, f"the old command doesn't name the new one: {words}")
    until(lambda: ran(page)[1:], "the result isn't written")
    until(lambda: lines("page", "The page is written."), lambda: f"the result isn't in the log: {now_missions(me)['page']}")
    time.sleep(5)
    home.picture("missions-in-the-end", json.dumps(list(now_missions(me).values()), indent=1))
    home.check(len(lines("gate", "Answer: crimson")) == 1, f"the answer stands in the log {len(lines('gate', 'Answer: crimson'))} times")
    home.check(len(lines("page", "The page is written.")) == 1, f"the result stands in the log {len(lines('page', 'The page is written.'))} times")
    screen.picture("missions-in-the-end")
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

    def land(session, number, *flags):
        pull(number, "a", "pending")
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
    land(painter, "12")
    land(buyer, "13", "--no-merge")
    screen = me.update()
    fails(painter, "12", "a", then="b")
    merges(painter, "12", "b")
    pull("13", "a", "pass")
    land(hanger, "14")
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
