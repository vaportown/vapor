# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Missions: from a brief to the archive, with a manager of one client and a worker of another."""
import re, sqlite3

from home import choice, comes, until
from journeys import journey


@journey("missions.list", "missions.wait", "missions.any-client", "missions.stop", limit=330)
def from_brief_to_archive(home):
    home.login("claude")
    home.login("codex")
    home.begin()
    home.set("manager", [
        {"when": "Keep the suite green", "status": "One worker fixes a screen test.", "next_check": 1200, "done": False,
         "actions": [{"do": "start", "client": "codex", "model": "astra", "effort": None, "brief": "Fix the screen test at 80 columns"}]},
        {"when": "Keep the suite green", "status": "The screen test is fixed.", "next_check": 3600, "done": False, "actions": []}])
    home.plan(**{"Fix the screen test": [["work", 3], ["say", "The test waits for the second frame."]]})
    me = home.screen()
    me.sees("Describe the work", "Opus")
    me.type("Keep the suite green")
    me.key("tab")
    me.tap("Mission")
    me.picture("board")
    me.key("enter")
    me.sees("1 active", "Keep the suite green")
    me.picture("new")
    worker = home.client("Fix the screen test", 200)
    model, effort = choice(worker["args"])
    home.check(worker["client"] == "codex" and "astra" in str(model) and effort == "max", f"the worker is {worker['client']} with {model} {effort}")
    row = r"Keep the suite green .*?"
    home.check(comes(lambda: re.search(row + "working", me.text()), 20), "its row doesn't say that it works")
    me.picture("worker")
    me.size(156, 60)
    me.sees("The screen test is fixed.", within=90)
    home.check(comes(lambda: re.search(row + r"\d[ap]\b", me.text(69)), 20), "its row doesn't say when the next check is")
    me.picture("after-its-worker")
    me.tap("1 active")
    me.key("right")
    me.sees("Open chat", "Pause", "Check now", "Archive")
    me.picture("opened")
    home.check(re.search("(Claude|Cld) ana.*(Codex|Cdx) ana", me.text()), "the usage goes away although there is room for it")
    me.tap("Pause")
    me.sees("paused")
    me.picture("paused")
    turns = len(home.calls("manager turn"))
    me.tap("Archive")
    me.sees("1 archived")
    me.picture("archived")
    me.key("esc")
    me.misses("Keep the suite green", cols=52)
    home.check(not comes(lambda: len(home.calls("manager turn")) > turns, 5), "a manager works for an archived mission")
    home.check(len([r for r in home.calls("prompt") if "Fix the screen test" in r["prompt"]]) == 1, "the worker's brief was sent more than once")


@journey("missions.limit", limit=400, new=True)
def at_its_limit(home):
    """A mission comes to its limit, and the person types a higher one. Later nobody can count what it used, and the person lets it go on.
    Vapor asks once each time, and no worker starts before the answer."""
    home.login("claude")
    home.begin()
    turn = {"when": "Keep the suite green", "next_check": 3600, "done": False}
    start = lambda brief: {"do": "start", "client": "claude", "model": "opus", "effort": None, "brief": brief}
    finish = lambda brief: home.tell(brief, "steps", steps=[["say", "It is fixed."]])
    starts = lambda brief, within: comes(lambda: [c for c in home.clients() if brief in c["first"]], within)
    home.set("manager", [{**turn, "status": "Two workers, one after the other.", "actions": [start("Fix the screen test"), start("Fix the parser")]}])
    home.plan(**{brief: [["work", 2], ["say", "I read it first."], ["work", 900]] for brief in ("Fix the screen test", "Fix the parser", "Fix the lexer")})
    me = home.screen()
    me.sees("Describe the work", "Opus")
    me.type("Keep the suite green")
    me.key("tab")
    me.tap("Mission")
    me.key("enter")
    me.sees("1 active", "Keep the suite green")
    home.client("I read it first.", 200)
    home.vapor("mission", "edit", "Keep the suite green", "--limit", "2")
    me.sees("of its 2 fuel", "Raise the limit, wait, or pause?", within=60)
    me.picture("asks-at-its-limit")
    finish("Fix the screen test")
    home.check(not starts("Fix the parser", 10), "a worker starts at the limit")
    me.tap("Other…")
    me.type("500")
    me.key("enter")
    me.misses("Raise the limit", cols=54)
    home.client("Fix the parser", 60)

    # Nothing else reads this column, so only the count breaks.
    with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as db:
        db.execute("ALTER TABLE used_days RENAME COLUMN output TO elsewhere")
    me.sees("Vapor can't count what this mission used", "Go on without the count", within=200)
    me.picture("asks-without-a-count")
    home.set("manager", [{**turn, "status": "Another worker fixes the lexer.", "actions": [start("Fix the lexer")]}])
    finish("Fix the parser")
    until(lambda: [r for r in home.calls("manager answers") if "Fix the lexer" in str(r["answer"])], "the manager gets no turn", 90)
    home.check(not starts("Fix the lexer", 10), "a worker starts although nobody can count")
    me.size(156, 60)
    me.tap("Keep the suite green", row=-1)
    me.sees("nothing new starts", "waits for the count", "at least")
    me.picture("opened-without-a-count")
    me.tap("Go on without the count", row=-1)
    home.client("Fix the lexer", 60)
    me.sees("Goes on without a count of its fuel.")
    me.picture("goes-on")
    with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as db:
        db.execute("ALTER TABLE used_days RENAME COLUMN elsewhere TO output")
    me.misses("Goes on without a count of its fuel.", "at least", within=60)
    me.picture("counts-again")


def timed(wait):
    def walk(home):
        import time
        home.login("claude")
        home.begin()
        turn = {"when": "Keep the suite green", "next_check": 3600, "done": False}
        home.set("manager", [{**turn, "status": "One worker.", "actions": [
            {"do": "start", "client": "claude", "model": "opus", "effort": None, "brief": "Fix the screen test"}]}])
        home.plan(**{"Fix the screen test": [["work", 2], ["say", "I read it first."], ["work", 900]]})
        me = home.screen()
        me.sees("Describe the work", "Opus")
        time.sleep(wait)
        began = time.time()
        me.type("Keep the suite green")
        me.key("tab")
        me.tap("Mission")
        me.key("enter")
        me.sees("1 active", "Keep the suite green")
        try:
            home.client("I read it first.", 250)
        finally:
            me.picture("then")
            for r in home.calls():
                more = " ".join(str(r.get(k, ""))[:110].replace("\n", " ") for k in ("args", "prompt", "answer", "step"))
                home.say(f"CALL {r['at'] - began:7.1f} {r['client']} {r['pid']} {r['is']} {more}")
            home.say("LOG", home.log("vapord"))
            home.say("MISSION", home.vapor("mission", "log", "Keep the suite green"))
    walk.says, walk.limit, walk.new = ("missions.limit",), 390, True
    return walk
