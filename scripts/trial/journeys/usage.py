# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""What the logins have left, in which order Vapor uses them, and what a person can do with one."""
from journeys import journey


@journey("usage.order", "usage.login", "usage.actions", limit=150)
def two_logins(home):
    """The login whose week ends first is used first. On hold, it is left alone."""
    home.login("claude", five=20, week=60, week_resets=100)
    ben = home.login("claude", "ben@example.com", ".claude-ben", five=10, week=30, week_resets=30)
    home.begin()
    home.vapor("harness", "add", "--provider", "claude", "--config-dir", str(ben), "--email", "ben@example.com")
    me = home.screen()
    me.sees("Claude ana", "Claude ben", "40%", "70%", "read now")
    text = me.text()
    home.check(text.index("Claude ben") < text.index("Claude ana"), "the login that resets first isn't the first one")
    me.picture("both")
    home.start_session("Fix the upload", "opus")
    home.check("ben" in str(home.client("Fix the upload")["login"]), "it didn't start with the login that resets first")
    me.tap("Claude ben")
    me.sees("Hold")
    me.picture("opened")
    me.tap("Hold")
    me.sees("on hold")
    me.picture("held")
    home.start_session("Name the page", "opus")
    home.check("ana" in str(home.client("Name the page")["login"]), "it started with a login on hold")


@journey("usage.line", "usage.forecast", limit=100)
def one_day(home):
    """The line above the logins, with a reset that comes soon and much left."""
    home.login("claude", five=20, five_resets=2, week=10, week_resets=5)
    home.login("codex", five=90, five_resets=4, week=40, week_resets=90)
    home.begin()
    me = home.screen()
    me.sees("Claude ana", "90%")
    me.picture("expires")
    home.check("Speed up" not in me.text() or "of its week" in me.text(), "“Speed up” gives a share without saying of what", finding=69)
