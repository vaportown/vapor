# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Closed sessions, and sessions that ended with Rex, come back with their conversations."""
from home import until
from journeys import journey


def option(args, *names):
    """What a client was started with, such as the model."""
    return next((args[i + 1] for i, a in enumerate(args[:-1]) if a in names), None)


@journey("sessions.reopen", "sessions.filter", limit=200)
def closed(home):
    """The person ends a session of each client, and opens it again from the list."""
    models = {"claude": ("opus", "xhigh"), "codex": ("sol", "high"), "agy": ("neon", "high")}
    for client in models:
        home.login(client)
    home.begin()
    me = home.screen()
    for client, (model, effort) in models.items():
        title = f"Tidy the {client} notes"
        home.start_session(title, model, effort)
        first = home.client(title)
        me.sees(title, "1 done")
        me.tap(title)
        home.front("Done.")
        home.app.type("/exit")
        home.app.key("enter")
        me.sees("Closed 1")
        me.tap("Closed")
        me.sees(title)
        me.picture(f"closed-{client}")
        home.check("Exited with status 0" not in me.text(), "a closed session says “Exited with status 0”", finding=70)
        me.tap(title)
        again = until(lambda: next((c for c in home.clients() if c["pid"] != first["pid"]), None), f"{client} doesn't come back")
        home.check(again["client"] == client and again["id"] == first["id"], f"{again['client']} has another conversation")
        home.front(title, "Done.", picture=f"again-{client}")
        home.check(option(again["args"], "--effort") == option(first["args"], "--effort"), "the effort is gone after reopening", finding=66 if client == "claude" else None)
        home.app.type("/exit")
        home.app.key("enter")
        me.sees("Closed 1")
        me.key("esc")


@journey("sessions.reopen", limit=200)
def rex_ended(home):
    """Rex ends under three sessions: one is done, one works, and one waits for an answer."""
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
    me.sees("rm -rf build", "1 done")
    me.picture("before")
    old = {c["id"] for c in home.clients()}
    home.picture("sessions", home.vapor("sessions"))
    home.stop("rex")
    until(lambda: not home.clients(), "clients live on without Rex")
    home.start_rex()
    me = home.screen("again")
    me.sees("ended with Rex.", "Reopen them")
    home.picture("ended-sessions", home.vapor("sessions"))
    me.sees("3 sessions ended with Rex.")
    me.picture("offer")
    me.tap("Reopen them")
    until(lambda: {c["id"] for c in home.clients()} == old, "not every conversation came back", 40)
    me.misses("ended with Rex")
    me.sees("Name the page", "Sort the photos", "Clean the build")
    me.picture("after")
    home.check("cut off" in me.text().lower() or "stopped" in me.text().lower(), "nothing says which session Rex cut off in the middle of its work", finding=68)
