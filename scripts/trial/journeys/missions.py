# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Missions: from a brief to the archive, with a manager of one client and a worker of another."""
import re

from home import choice, comes, until
from journeys import journey


@journey("missions.list", "missions.next-check", "missions.any-client", "missions.stop", limit=330)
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
    me.sees("1 mission active", "Keep the suite green")
    me.picture("new")
    worker = home.client("Fix the screen test", 200)
    model, effort = choice(worker["args"])
    home.check(worker["client"] == "codex" and "astra" in str(model) and effort == "max", f"the worker is {worker['client']} with {model} {effort}")
    me.sees("1 worker")
    me.picture("worker")
    me.sees("The screen test is fixed.", within=90)
    home.check(comes(lambda: re.search(r"check (in )?\d", me.text()), 20), "it doesn't say when the next check is")
    me.picture("after-its-worker")
    me.size(156, 60)
    me.tap("1 mission active")
    me.tap("Keep the suite green", cols=52)  # The preview beside the list has the title, too.
    me.sees("Open", "Pause", "Archive")
    me.picture("opened")
    home.check("Claude ana" in me.text() and "Codex ana" in me.text(), "the usage goes away although there is room for it")
    me.tap("Pause")
    me.sees("paused")
    me.picture("paused")
    turns = len(home.calls("manager turn"))
    me.tap("Archive")
    me.sees("1 mission archived")
    me.picture("archived")
    me.key("esc")
    me.misses("Keep the suite green", cols=52)
    home.check(not comes(lambda: len(home.calls("manager turn")) > turns, 5), "a manager works for an archived mission")
    home.check(len([r for r in home.calls("prompt") if "Fix the screen test" in r["prompt"]]) == 1, "the worker's brief was sent more than once")
