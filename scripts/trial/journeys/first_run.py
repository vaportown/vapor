# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The first start of Vapor, up to a session that is done."""
from home import comes, until
from journeys import journey


@journey("usage.first-run", limit=150)
def nothing_installed(home):
    """No client is there. Vapor notices when one comes, somebody signs in to it, and the first session starts."""
    home.begin(new=True)
    me = home.screen()
    me.sees("Add a login to start your first session.", "Claude Code", "Codex", "Antigravity", "not installed")
    me.picture("nothing")
    home.install("claude")
    me.sees("not signed in", "Sign in to Claude Code", within=40)
    me.picture("installed")
    me.tap("Sign in to Claude Code")
    home.front("Paste code here", within=30, picture="signs-in")
    home.app.key("enter")
    me.sees("Should Vapor write a short summary of each part of a session?", within=40)
    me.picture("signed-in")
    tabs = [name for _, _, tabs in home.app.tree() for _, name, _ in tabs]
    home.check(not any("login" in name for name in tabs), f"the tab of the finished sign-in stays: {tabs}", finding=53)
    me.tap("No")
    me.sees("Cmd+J")
    me.tap("No")
    me.sees("Describe the work", "Opus")
    me.type("Name the page")
    me.key("enter")
    me.sees("1 done")
    me.picture("first-session")
    home.check("summary" not in [r["is"] for r in home.calls()], "it writes summaries although the person said no")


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
    home.app.open("settings", ["sh", "-c", "env | grep -E '^(REX|XDG|HOME)'; rex config check | head -3; ls -a ~ ~/.config; sleep 9"], home.root)
    home.front("bindings", picture="rex-in-a-pane")
    home.picture("rex-outside", home.run("rex", "config", "check").stdout[:200])
    until((home.root / ".config/rex/init.lua").exists, "the key isn't in Rex's settings", 5)
    me.sees("Describe the work", "Add a login…")
    me.type("Fix the flaky upload test")
    me.key("enter")
    me.sees("1 working")
    me.picture("working")
    me.sees("1 done")
    me.tap("Fix the flaky upload test")
    home.front("Fix the flaky upload test", "Done.")
