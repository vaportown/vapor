# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Closed sessions, and sessions that ended with Rex, come back with their conversations."""
import time

from home import choice, comes, until
from journeys import journey


CLOSED = "Closed"  # The heading, while the list shows only the closed sessions.


@journey("sessions.reopen", "sessions.search", limit=200)
def closed(home):
    """The person ends a session of each client, and opens it again from the list."""
    models = {"claude": ("opus", "xhigh"), "codex": ("sol", "high"), "agy": ("neon", "high")}
    for client in models:
        home.login(client)
    home.begin()
    me = home.screen()

    # Each pass leaves one more conversation closed. The previous count can
    # outlive the idle row until the next feed update.
    for listed, (client, (model, effort)) in enumerate(models.items(), start=1):
        title = f"Tidy the {client} notes"
        home.start_session(title, model, effort)
        first = home.client(title)
        me.sees(title, "1 idle")
        me.tap(title)
        me.sees("‹ Back", "Rex")
        me.key("ctrl+r")
        home.front("Done.")
        pane = home.app.front_tab()
        me.key("esc")  # Leave the reader so the grid shows the closed count.
        home.app.show(*pane)
        home.app.type("/exit")
        home.app.key("enter")
        me.misses("1 idle")
        me.tap(f"{listed} closed")
        me.sees(CLOSED, title)
        me.picture(f"closed-{client}")
        home.check("Exited with status 0" not in me.text(), "a closed session says “Exited with status 0”")
        me.tap(title)
        again = until(lambda: next((c for c in home.clients() if c["pid"] != first["pid"]), None), f"{client} doesn't come back")
        home.check(again["client"] == client and again["id"] == first["id"], f"{again['client']} has another conversation")
        home.front(title, "Done.", picture=f"again-{client}")
        opened = home.app.front_tab()
        # Vapor may name the release that the conversation ran with where it named the family before.
        had, has = ((c["model"], choice(c["args"])[1]) for c in (first, again))
        home.check(has == had, f"it had {had} and has {has}")
        me.misses(f"{listed} closed")
        if listed == 1:
            home.check(comes(lambda: CLOSED not in me.text(), 5), "the closed sessions stay on screen when none is left")
        if CLOSED in me.text():
            me.key("esc")
        me.sees("1 idle")
        home.app.close(*opened)
        me.key("esc")


@journey("sessions.reopen", limit=200)
def rex_ended(home):
    """Rex ends under three sessions: one is idle, one works, and one waits for an answer."""
    home.login("claude")
    home.login("codex")
    home.approvals("off")
    home.begin()
    home.plan(**{"Sort the photos": [["work", 1], ["say", "One of three folders is done."], ["did", "read", "photos.txt"], ["work", 600]],
                 "Clean the build": [["run", "rm -rf build", "Start from nothing"], ["say", "Clean."]]})
    me = home.screen()
    home.start_session("Name the page", "opus")
    home.start_session("Sort the photos", "opus")
    home.start_session("Clean the build", "astra")
    me.sees("rm -rf build", "1 idle")
    me.picture("before")
    time.sleep(20)  # Vapor looks which conversation Codex has at the start, and again after 15 s.
    was = home.clients()
    home.picture("sessions", home.vapor("sessions"))
    home.stop("rex")
    until(lambda: not home.clients(), "clients live on without Rex")
    home.start_rex()
    me = home.screen("again")
    me.sees("ended with Rex", "Reopen them")
    home.picture("ended-sessions", home.vapor("sessions"))
    home.check(comes(lambda: "3 sessions ended with Rex, 2 of them in the middle of work." in me.text(), 15),
               "it doesn't count the session that asked for something in its first turn")
    me.picture("offer")
    me.tap("Reopen them")
    until(lambda: {c["id"] for c in home.clients()} >= {c["id"] for c in was if c["client"] == "claude"}, "not every conversation came back", 40)
    me.misses("ended with Rex")
    me.sees("Name the page", "↺ Sort the photos")
    me.misses("↺ Name the page")
    me.picture("after")
    me.tap("Sort the photos")
    home.front("Sort the photos", "folders is done")
    me.misses("↺ Sort the photos")
