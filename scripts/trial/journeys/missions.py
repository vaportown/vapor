# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Missions: from a brief to the archive, with a manager of one client and a worker of another."""
import re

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
    home.check(not home.client("You are the chat of a Vapor mission")["suggests"], "Claude Code still suggests prompts in the mission's chat")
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
