# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The update from an earlier 0.8 to the programs under test, and the way back. Skipped while these are that release themselves."""
import json, time
from collections import Counter

from home import comes, processes, until
from journeys import journey
from journeys.update import ended, now_missions, prompts
from old import LAST
from update import Person, program


def versions(home):
    """How many programs of each version run in this home."""
    return dict(Counter(filter(None, map(program, processes(home.root)))))


@journey("sessions.count", "queue.answer-once", limit=290, new=True)
def sessions(home):
    """Sessions that work, ask, and are idle go on through the update, the way back, and a second update. Those at rest change to the new
    program by themselves. One of Vapor's screens stands open during the update."""
    home.approvals("off")
    home.plan(**{
        "Write the text": [["work", 900, "Writing"]],
        # Right after the person's Enter a request can be answered in its pane only.
        "Clean up": [["work", 2], ["run", "rm -rf build", "Remove the old build"], ["work", 1], ["say", "Cleaned."], ["wait"]],
        "Say hello": [["say", "Hello."], ["wait"]]})
    me = Person(home, moves=True, since=LAST)
    earlier = me.open()
    writer = me.session("writer", "Write the text")
    asks = me.session("asks", "Clean up")
    idle = [me.session(client, "Say hello", client) for client in ("codex", "agy")]
    every = [writer, asks, *idle]
    me.has(*every)
    earlier.sees("rm -rf build", "Allow once")
    screen = me.update()
    me.has(*every)
    home.say("right after the update these programs run:", versions(home))
    screen.sees("rm -rf build", "Allow once")
    screen.picture("updated")
    earlier.picture("opened-before")
    screen.tap("Allow once")
    asks.tab.sees("Cleaned.")
    me.moved(asks, *idle)
    me.has(*every)
    home.say("when the idle sessions have moved:", versions(home))
    screen.end()
    earlier.end()
    me.go_back()
    me.has(*every)
    screen = me.open()
    screen.sees("writer", "asks", "codex", "agy")  # The names that the person gave them.
    screen.picture("back")
    screen.end()
    screen = me.update()
    me.has(*every)
    screen.type("Say goodbye")
    screen.key("enter")
    home.client("Say goodbye", 40)
    screen.sees("Say goodbye")
    screen.picture("updated-again")
    me.over(*every)
    me.all_well()


@journey("limit.wait", limit=290, new=True)
def waits(home):
    """Two sessions wait at their limit during the update: one of Codex for two minutes, and one of Claude for days, until the person claims a
    reset at the maker. Both still wait afterwards, and each goes on once."""
    home.approvals("off")
    home.plan(**{"Fix the upload": [["work", 1], ["say", "The retry starts too early."], ["limit", "week", 108 * 3600]],
                 "Test the door": [["work", 1], ["say", "It sticks."], ["limit", "five", 100]],
                 "ontinu": [["work", 2], ["say", "It is done."], ["wait"]]})
    me = Person(home, clients=("claude", "codex"), moves=True, since=LAST)
    home.vapor("settings", "other-clients", "off")
    far = me.session("far", "Fix the upload")
    near = me.session("near", "Test the door", "codex")

    def wait():
        """Both stand at their limit, and nobody has told them to go on."""
        return all((me.client(s) or {}).get("state") == "limit" and len(prompts(home, s)) == 1 for s in (far, near))
    until(wait, "they don't reach their limits", 30)
    reset = json.loads((home.root / ".codex/trial.json").read_text())["five_resets"]
    screen = me.update()
    me.has(far, near)
    home.say(f"the update is over {reset - time.time():.0f} s before the reset of Codex")
    home.check(wait(), f"they don't wait any more: {[(s.name, me.client(s)['state'], prompts(home, s)) for s in (far, near)]}")
    screen.picture("updated")
    until(lambda: prompts(home, near)[1:], "the session of Codex doesn't go on after its reset", max(0, reset - time.time()) + 60)
    said = [call["at"] for call in home.calls("prompt") if call["pid"] == near.pid][1]
    home.check(said >= reset, f"it went on {reset - said:.0f} s before the reset")
    home.check(wait() or len(prompts(home, far)) == 1, "the session of Claude went on without a reset")
    home.meter("claude", week=0)
    home.act(do="login", id="claude:ana-example", act="read_again")
    until(lambda: prompts(home, far)[1:], "the session of Claude doesn't go on after the reset that the person claimed", 60)
    for session in (far, near):
        session.tab.sees("It is done.")
    me.moved(far, near)
    me.has(far, near)
    screen.picture("after")
    home.check(not comes(lambda: len(prompts(home, far)) + len(prompts(home, near)) > 4, 6), "one of them was told to go on twice")
    me.all_well()


@journey("queue.answer-once", "queue.person-answers", limit=290, new=True)
def questions(home):
    """Two questions are open during the update: one whose `vapor ask` waits, and one that no program waits for. The person answers the first
    after the update and the second after the way back. Each answer arrives once."""
    home.approvals("off")
    paint = [["ask", "Which colour?", ["crimson", "azure"]], ["say", "The door is painted."], ["wait"]]
    home.plan(**{"Paint the door": paint, "Hang the door": [["ask", "Which side?", ["hinge left", "hinge right"], ["--no-wait"]], ["say", "Asked for the side."], ["wait"]]})
    me = Person(home, clients=("claude", "codex"), since="0.8.0")

    def asked():
        return sorted(need["text"] for need in me.feed()["needs"])
    painter = me.session("painter", "Paint the door")
    hanger = me.session("hanger", "Hang the door", "codex")
    until(lambda: len(asked()) == 2, lambda: f"the queue has {asked()}", 30)
    screen = me.update()
    screen.sees("Which colour?", "crimson", "Which side?")
    time.sleep(5)
    before = ended(home, painter)
    home.say("the `vapor ask` that waited:", before or "still waits")
    if before:  # It lost the daemon. An agent that reads this asks again.
        home.check(before[0][0] != 0 and "vapord" in before[0][1], f"it ended with {before[0]}")
        home.tell(painter.id, "steps", steps=paint)
        time.sleep(2)
    home.check(len(asked()) == 2, f"after the update the queue has {asked()}")
    screen.picture("two-questions")
    screen.tap("crimson")
    screen.misses("Which colour?")
    code, words = until(lambda: ended(home, painter)[len(before):], "the answer doesn't reach `vapor ask`", 30)[0]
    home.check(code == 0 and "crimson" in words, f"`vapor ask` ended with {code}: {words}")
    painter.tab.sees("The door is painted.")
    screen.end()
    me.go_back()
    screen = me.open()
    screen.sees("Which side?", "hinge left")
    screen.picture("back")
    screen.tap("hinge left")
    screen.misses("Which side?")
    typed = until(lambda: prompts(home, hanger)[1:], "the session that doesn't wait doesn't hear of its answer", 45)[0]
    home.check("Which side?" in typed and "hinge left" in typed, f"the session got: {typed}")
    screen.end()
    me.update()
    me.has(painter, hanger)
    home.check(not comes(lambda: asked() or len(prompts(home, painter)) > 1 or len(prompts(home, hanger)) > 2, 6), f"an answered question came back: {asked()} {prompts(home, hanger)}")
    me.all_well()


@journey("missions.list", "missions.wait", limit=400, new=True)
def mission(home):
    """A mission whose worker is at work goes through the update, the way back, and a second update. The worker goes on, its manager looks again
    after the result, and nothing starts twice."""
    home.approvals("off")
    home.set("manager", [
        {"when": "Keep the suite green", "status": "One worker fixes a screen test.", "next_check": 1200, "done": False,
         "actions": [{"do": "start", "client": "codex", "model": "astra", "effort": None, "brief": "Fix the screen test at 80 columns"}]},
        {"when": "Keep the suite green", "status": "The screen test is fixed.", "next_check": 3600, "done": False, "actions": []}])
    home.plan(**{"Fix the screen test": [["work", 900]]})
    me = Person(home, clients=("claude", "codex"), since=LAST)
    screen = me.open()
    screen.type("Keep the suite green")
    screen.key("tab")
    screen.tap("Mission")
    screen.key("enter")
    screen.sees("1 active", "Keep the suite green")
    worker = home.client("Fix the screen test", 200)["pid"]
    for way in (me.update, me.go_back, me.update):
        screen = way()
        found = [m for _, _, m in now_missions(me).values() if m["title"] == "Keep the suite green"]
        home.check(len(found) == 1 and found[0]["workers"], f"after the {way.__name__} the mission is {found}")
        home.check(home.client("Fix the screen test")["pid"] == worker, f"after the {way.__name__} another worker is there")
    screen.sees("1 active", "Keep the suite green")
    screen.picture("updated-again")
    home.tell(worker, "steps", steps=[["say", "The test waits for the second frame."], ["wait"]])
    screen.sees("The screen test is fixed.", within=120)
    briefs = [call for call in home.calls("prompt") if "Fix the screen test" in call["prompt"]]
    home.check(len(briefs) == 1, f"its worker was started {len(briefs)} times")
    me.all_well()
