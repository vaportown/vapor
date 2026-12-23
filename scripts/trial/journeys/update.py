# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The update from 0.7.85, the way back, and what can go wrong on the way."""
import json, time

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
    screen.sees("rm -rf build", "Allow once")
    screen.picture("updated")
    screen.tap("Allow once")
    asks.tab.sees("Cleaned.")
    me.moved(*idle)
    me.has(*every)
    screen.key("q")
    me.go_back()
    me.has(*every)
    me.update().picture("updated-again")
    me.has(*every)
    me.over(*every)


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
    screen.sees("Which colour?", "crimson", "3 need you")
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
    screen.key("q")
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


@journey("queue.first", "queue.next", "queue.answer-once", "approvals.off", limit=290)
def requests(home):
    """Permission requests of all three clients, asked before the update, are allowed or rejected on the new screen."""
    home.approvals("off")
    me = Person(home)
    left, sessions = {}, []
    for client in ("claude", "codex", "agy"):
        for what, answer in (("build", "Allow once"), ("dist", "Reject")):
            command = f"rm -rf {client}-{what}"
            home.plan(**{f"Remove {client}-{what}": [["run", command, "Start from nothing"], ["work", 1], ["say", "Removed."], ["wait"]]})
            session = me.session(f"{client}-{what}", f"Remove {client}-{what}", client)
            left[command] = (session, answer)
            sessions.append(session)
    screen = me.update()
    screen.sees("6 need you", "Allow once")
    screen.picture("six-requests")
    while left:
        command = until(lambda: next((c for c in left if c in screen.text() and "Allow once" in screen.text()), None),
                        lambda: f"none of {list(left)} is on the screen: {screen.text()[:600]}")
        session, answer = left.pop(command)
        home.check(not answers(home, session), f"{command} had an answer before the person gave one: {answers(home, session)}")
        screen.tap(answer)
        screen.misses(command)
        got = until(lambda: answers(home, session), f"the answer to {command} didn't reach {session.name}")
        home.check(len(got) == 1 and got[0].startswith("Yes") == (answer == "Allow once"), f"{session.name} should get “{answer}” and got {got}")
    me.has(*sessions)

    asks = sessions[2]
    home.tell(asks.id, "steps", steps=[["run", "rm -rf cache", "Start from nothing"], ["say", "The cache is gone."], ["wait"]])
    screen.sees("rm -rf cache", "Allow once")
    screen.key("q")
    me.go_back()
    asked = json.loads(home.vapor("notification", "ls"))["notifications"]
    home.picture("asked-in-the-old-version", json.dumps(asked, indent=1))
    home.check(len(asked) == 1 and "rm -rf cache" in json.dumps(asked), f"after the way back the queue has {len(asked)} requests")
    screen = me.update()
    screen.sees("rm -rf cache", "Allow once")
    screen.tap("Allow once")
    asks.tab.sees("The cache is gone.")
    home.check(all(len(answers(home, s)) == (2 if s is asks else 1) for s in sessions), f"a session got an answer twice: {[(s.name, answers(home, s)) for s in sessions]}")
    me.has(*sessions)
