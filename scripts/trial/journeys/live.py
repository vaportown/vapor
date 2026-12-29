# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""What goes on in a session, in the row under its title."""
import os
import re
import signal
import sys

import gh
from home import HERE, until
from journeys import journey
from journeys.limits import claudes

WINDOW = (80, 60)  # Ctrl+F gives each session the full width for its activity row.


def under(me, title):
    """The row under this title in the list of sessions."""
    rows = me.rows()
    at = next((n for n, row in enumerate(rows[:-1]) if title in row), None)
    return "" if at is None else re.sub("[─━▕]", " ", rows[at + 1]).strip()


def says(me, title, *words, within=20):
    until(lambda: all(w in under(me, title) for w in words), lambda: f"under “{title}” stands “{under(me, title)}” instead of {words}", within)
    me.home.say("sees under", title, *words)


@journey("sessions.live", limit=200)
def each_client(home):
    """Each client waits for a command, and something else runs beside its turn. The row says both, and never what the command was given."""
    for client in ("claude", "codex", "agy"):
        home.login(client)
    home.set("reports", True)
    home.window = WINDOW
    home.begin()
    home.plan(**{
        # A workflow has words of its own, so it isn't in the number.
        "Sort the menu": [["work", 1], ["counts", "sort-menu", 1, 4], ["helpers", [["Check the photos", 900]]],
                          ["runs", "cargo test --workspace -- zebra", 900]],
        "Name the page": [["leaves", "npm run serve"], ["runs", "npm run build -- --mode zebra", 900]],
        "Turn the photos": [["counts", "Photo", 2, 5], ["leaves", "make serve"], ["runs", "go vet ./zebra/...", 900]]})
    me = home.screen()
    home.wait_for_logins(3)
    for prompt, model in (("Sort the menu", "opus"), ("Name the page", "sol"), ("Turn the photos", "neon")):
        home.start_session(prompt, model)
    me.sees("3 working", within=40)
    me.key("ctrl+f")
    says(me, "Sort the menu", "sort-menu 1/4", "cargo test", "1 in the background")
    says(me, "Name the page", "npm run build", "1 in the background")
    # The first look for the record of a new conversation comes after two seconds, and the regular one after fifteen.
    says(me, "Turn the photos", "Steps 2/5", "go vet", "1 in the background", within=9)
    me.picture("working")
    told = [under(me, title) for title in ("Sort the menu", "Name the page", "Turn the photos")]
    home.check("zebra" not in " ".join(told), f"a row says what its command was given: {told}")

    home.tell("Sort the menu", "steps", steps=[["counts", "sort-menu", 3, 4], ["runs", "git push origin main", 900]])
    says(me, "Sort the menu", "sort-menu 3/4", "git push")
    home.tell("Sort the menu", "steps", steps=[["counts", "sort-menu", 4, 4], ["runs", "git push origin main", 900]])
    until(lambda: under(me, "Sort the menu").startswith("git push"), lambda: f"the workflow is over, and the row says {under(me, 'Sort the menu')}")
    home.tell("Turn the photos", "steps", steps=[["counts", "Photo", 5, 5], ["say", "All of them stand upright."], ["wait"]])
    me.misses("Steps ", "go vet")

    # A client shortens its conversation, and nothing else goes on until it is through.
    for title, words in (("Sort the menu", "Compacting conversation"), ("Name the page", "Compacting context")):
        home.tell(title, "steps", steps=[["work", 900, words]])
        until(lambda: under(me, title) == "Compacting its conversation", lambda: f"under “{title}” stands “{under(me, title)}” while it compacts")
    me.picture("compacting")
    home.tell("Name the page", "steps", steps=[["runs", "npm run lint", 900]])
    says(me, "Name the page", "npm run lint")
    # It dies during its command, and its record never says how that ended.
    os.kill(home.client("Name the page")["pid"], signal.SIGKILL)
    me.misses("npm run lint")
    me.picture("after")


@journey(limit=200)
def two_moves(home):
    """The session moves to another login twice. Each time its row says where to, and nothing else until it is there."""
    home.window = WINDOW
    claudes(home, "ben", "cem", week_resets=60)
    home.plan(**{"Fix the upload": [["work", 3], ["limit", "week", 60 * 3600]], "ontinu": [["work", 3], ["limit", "week", 90 * 3600]]})
    home.set("slow", 4)  # Nobody can read what a client does that starts at once.
    me = home.screen()
    me.key("ctrl+f")
    home.start_session("Fix the upload", "opus", "max")
    left = ["ben", "cem"]
    for n in (1, 2):
        to = until(lambda: next((name for name in left if under(me, "Fix the upload") == f"Moving to Claude {name}"), None),
                   lambda: f"no move number {n}, but “{under(me, 'Fix the upload')}”", 60)
        home.say("moves to", to)
        me.picture(f"move-{n}")
        left.remove(to)
        if n == 2:
            home.plan(ontinu=[["runs", "cargo test", 900]])
    says(me, "Fix the upload", "cargo test", within=60)
    me.picture("after")


@journey(limit=290)
def pull_request(home):
    """A session hands over a pull request and ends its turn. The row follows the checks until it is merged."""
    file = home.bin / "gh"
    file.write_text(f'#!/bin/sh\nexec {sys.executable} -I {HERE}/gh.py "$@"\n')
    file.chmod(0o755)

    def checks(*results):
        with gh.pulls(home.x) as pulls:
            pulls["7"] = {**pulls.get("7", {}), "state": "OPEN", "sha": "a" * 40,
                          "checks": [{"name": f"Part {n}", "result": result, "run": n} for n, result in enumerate(results, 1)]}
    checks("pass", "pending", "pending")
    home.login("claude")
    home.window = WINDOW
    home.begin()
    home.plan(**{"Paint the door": [["shell", f"vapor land --merge https://github.com/acme/door/pull/7 --head {'a' * 40} --base main"], ["say", "Handed over."], ["wait"]]})
    me = home.screen()
    me.key("ctrl+f")
    home.start_session("Paint the door", "opus")
    says(me, "Paint the door", "acme/door#7 1/3 checks passed", within=60)
    me.sees("1 landing")
    me.picture("checks")
    checks("pass", "pass", "pass")
    says(me, "Paint the door", "PR #7 merged", within=90)
    me.picture("merged")
