# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The first start of Vapor, up to a session that is done."""
from home import until
from journeys import journey


@journey("usage.first-run", "prompt.start", "sessions.open", limit=120)
def three_clients(home):
    for client in ("claude", "codex", "agy"):
        home.login(client)
    home.begin(new=True)
    me = home.screen()
    me.sees("Add Claude Code, Codex, and Antigravity", "signed in")
    me.picture("three-clients")
    me.key("enter")
    me.sees("Should Vapor write a short summary of each part of a session?")
    me.picture("summaries")
    me.tap("Write summaries")
    me.sees("Should Cmd+J bring you to Vapor from anywhere in Rex?")
    me.picture("key")
    me.tap("Add the key")
    home.picture("rex-config", home.run("rex", "config", "check").stdout)
    until((home.root / ".config/rex/init.lua").exists, "the key isn't in Rex's settings", 5)
    me.sees("Describe the work", "Add a login…")
    me.type("Fix the flaky upload test")
    me.key("enter")
    me.sees("1 working")
    me.picture("working")
    me.sees("1 done")
    me.tap("Fix the flaky upload test")
    home.front("Fix the flaky upload test", "Done.")
