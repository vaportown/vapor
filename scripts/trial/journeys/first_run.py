# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""The first start of Vapor, through the first reply."""
import json

from home import comes, until
from journeys import journey


@journey("settings.first-run", limit=150)
def nothing_installed(home):
    """No client is there. Vapor notices when one comes, somebody signs in to it, turns the summaries off, and the first session starts."""
    home.begin(new=True)
    me = home.screen()
    me.sees("Use a subscription login", "Claude Code", "Codex", "Antigravity", "Grok Build", "not installed")
    me.picture("nothing")
    home.install("claude")
    me.sees("not signed in", "Sign in to Claude Code", within=40)
    me.picture("installed")
    me.tap("Sign in to Claude Code")
    home.front("Paste code here", within=30, picture="signs-in")
    home.app.key("enter")
    me.sees("Vapor does these without asking.", "Keep these", within=40)
    me.picture("signed-in")

    def tabs():
        return [name for _, _, tabs in home.app.tree() for _, name, _ in tabs]
    home.check(comes(lambda: not any("login" in name for name in tabs()), 8), f"the tab of the finished sign-in stays: {tabs()}")
    me.tap("Summarize sessions")
    me.sees("[ ] Summarize sessions", "[✓] Claim usage resets")
    me.picture("one-off")
    me.tap("Keep these")
    me.sees("Cmd+J")
    me.tap("No")
    me.sees("Describe the work", "Opus")
    me.type("Name the page")
    me.key("enter")
    me.sees("1 idle")
    me.picture("first-session")
    home.check("summary" not in [r["is"] for r in home.calls()], "it writes summaries although the person said no")


@journey("settings.first-run", "prompt.default", "prompt.start", "sessions.open", limit=120)
def three_clients(home):
    for client in ("claude", "codex", "agy"):
        home.login(client)
    home.begin(new=True)
    me = home.screen()
    me.sees("Add Claude Code, Codex, and Antigravity", "signed in")
    me.picture("three-clients")
    me.key("enter")
    me.sees("Vapor does these without asking.", "Claude, Codex,", "Antigravity,", "20 cents a day.", "Keep these")
    me.picture("list")
    me.key("enter")
    me.sees("Should Cmd+J bring you to Vapor from anywhere in Rex?")
    saved = home.vapor("settings", "summarize-sessions")
    home.check("Claude, Codex, or Antigravity" in saved, f"The saved summary readers were {saved}")
    me.picture("key")
    me.tap("Add the key")
    until((home.root / ".config/rex/init.lua").exists, "the key isn't in Rex's settings", 5)
    me.sees("Describe the work", "Add a login…", "· Astra")
    billing = json.loads(home.vapor("opencode", "status", "--json"))
    home.check(billing["paid_fallback"] is False and billing["weekly_limit_set"] is False,
               "setup authorized paid work or saved a weekly limit")
    me.type("Fix the flaky upload test")
    me.key("enter")
    me.sees("1 working")
    home.check(home.client("Fix the flaky upload test")["client"] == "codex", "the first start skipped Codex")
    me.picture("working")
    # A summary can add a title prefix and wrap the request onto two rows.
    me.sees("1 idle", "Fix the flaky", "upload test")
    me.tap("Fix the flaky")
    me.sees("‹ Back", "Rex")
    me.key("ctrl+r")
    home.front("Fix the flaky upload test", "Done.")


@journey("settings.first-run", "prompt.start", limit=150)
def one_client(home):
    """Only Codex is signed in, and Claude Code waits for a sign-in. The prompt keeps what the person wrote before any login was there."""
    home.login("codex")
    home.install("claude")
    home.begin(new=True)
    me = home.screen()
    me.sees("Add Codex", "not signed in", "Sign in", "not installed", "Install")
    me.type("Fix the upload")
    me.sees("Fix the upload")
    me.picture("one-client")
    me.tap("Add Codex")
    me.sees("Vapor does these without asking.", "Fix the upload")
    me.picture("list")
    me.tap("Keep these")
    me.sees("Should Cmd+J", "Fix the upload")
    me.tap("No")
    me.misses("Should Cmd+J", "Vapor does these without asking.")
    me.sees("Fix the upload", "Add a login…")
    me.picture("ready")
    me.key("enter")
    home.check(home.client("Fix the upload")["client"] == "codex", "another client started than the only one with a login")


@journey("settings.first-run", "usage.actions", "prompt.start", limit=120, new=True)
def grok(home):
    """Sign in to Grok Build as the only client. The draft survives setup and starts one subscription session."""
    home.install("grok")
    home.begin(new=True)
    me = home.screen()
    me.sees("Sign in to Grok Build")
    prompt = "Check the import"
    me.type(prompt)
    me.sees(prompt)
    me.tap("Sign in to Grok Build")
    home.front("Sign in with Grok Build", "for Cursor", "for a Grok account", "Paste code here", picture="grok-sign-in")
    home.check(not home.calls("prompt"), "a prompt ran during sign-in")
    home.app.key("enter")
    me.sees("Keep these", prompt, within=40)
    me.tap("Keep these")
    me.sees("Should Cmd+J", prompt)
    me.tap("No")
    home.wait_for_logins(1)
    me.sees("Grok 5 Beta", prompt)
    me.picture("grok-only")
    home.check(not home.calls("prompt"), "adding the login sent a draft")
    me.key("enter")
    me.sees("Started Grok 5 Beta")
    me.key("enter")
    home.front("Grok 5 Beta received", prompt, picture="first-grok")
    started, = home.calls("prompt")
    home.check(started["client"] == "grok" and started["prompt"] == prompt, "the first session missed the draft")
