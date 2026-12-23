# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""A session reaches the usage limit of its login in the middle of its work."""
import re

from home import comes, until
from journeys import journey

WORK = {"Fix the upload": [["work", 2], ["say", "The retry starts too early."], ["did", "read", "src/upload.rs"], ["work", 1], ["limit", 7200]]}


def begin(home, *more):
    """Rex, Vapor, and a session that will reach its limit, open in front of the person."""
    home.begin()
    for command in more:
        home.vapor(*command)
    home.plan(**WORK)
    me = home.screen()
    home.start_session("Fix the upload", "opus")
    first = home.client("Fix the upload")
    me.tap("Fix the upload")
    home.front("Fix the upload")
    return me, first


def moved(home, first, client, within=45):
    """Waits until another process has taken over, and checks that the old one ended after it came."""
    until(lambda: any(r["pid"] == first["pid"] for r in home.calls("ended")), "the old client doesn't end", within)
    new = until(lambda: next((c for c in home.clients() if c["pid"] != first["pid"]), None), "no other client is there")
    home.check(new["client"] == client, f"it went on with {new['client']}")
    rows = home.calls()
    came = next(i for i, r in enumerate(rows) if r["pid"] == new["pid"])
    went = next(i for i, r in enumerate(rows) if r["pid"] == first["pid"] and r["is"] == "ended")
    home.check(came < went, "the old client ended before the new one was there")
    return new


@journey("limit.switch", "limit.safe", limit=150)
def other_login(home):
    home.login("claude")
    ben = home.login("claude", "ben@example.com", ".claude-ben")
    me, first = begin(home, ("harness", "add", "--provider", "claude", "--config-dir", str(ben), "--email", "ben@example.com"))
    new = moved(home, first, "claude")
    home.check(new["account"] != first["account"], "it has the same login as before")
    home.front("Continued on", "Done.", picture="continued")
    me.sees("1 done")
    me.picture("after")


@journey("limit.other-client", "limit.safe", limit=150)
def other_client(home):
    home.login("claude")
    home.login("codex")
    me, first = begin(home)
    moved(home, first, "codex")
    home.front("Continued", picture="continued")
    line = next(line for line in home.app.text().splitlines() if "Continued" in line)
    home.check("Codex" in line, f"the line in the pane doesn't name the new client: {line}", finding=71)
    me.sees("Codex")
    me.picture("after")


def nobody_has_room(home, client, model):
    """The only login is used up. The session waits, says so, and goes on after the reset."""
    home.login(client)
    home.begin()
    home.plan(**{"Fix the upload": [["work", 1], ["say", "The retry starts too early."], ["limit", 60], ["work", 3], ["say", "It waits for the lock."]]})
    me = home.screen()
    home.start_session("Fix the upload", model)
    first = home.client("Fix the upload")
    until(lambda: home.client(str(first["pid"]))["state"] == "limit", "it reaches no limit")
    # Vapor would read the time of the reset by itself within three minutes.
    home.act(do="login", id=f"{client}:ana-example", act="read_again")
    me.sees("Fix the upload", "limit")
    me.picture("waits")
    home.check("harness" not in me.text(), "the item says “harness” where the prompt says “login”", finding=37)
    me.tap("Fix the upload")
    home.front("again", picture="waits")
    said = until(lambda: [r for r in home.calls("step") if r["step"] == "say"][1:], "it doesn't go on after the reset", 150)
    full = next(r["at"] for r in home.calls("step") if r["step"] == "limit")
    home.check(said[0]["at"] >= full + 59, f"it went on {said[0]['at'] - full:.0f} s after the limit, before the reset")
    me.sees("1 done")
    me.picture("after")
    home.check(not comes(lambda: len(home.calls("prompt")) > 2, 6), "it was told to go on more than once")


@journey("limit.wait", limit=240)
def claude_waits(home):
    nobody_has_room(home, "claude", "opus")


@journey("limit.wait", limit=240)
def codex_waits(home):
    nobody_has_room(home, "codex", "sol")


@journey("limit.draft", limit=150)
def draft(home):
    """The person types while the replacement starts, so the session stays where the draft is. Only Codex has a prompt at its limit."""
    home.login("codex")
    ben = home.login("codex", "ben@example.com", ".codex-ben")
    home.begin()
    home.vapor("harness", "add", "--provider", "codex", "--config-dir", str(ben), "--email", "ben@example.com")
    home.plan(**WORK)
    me = home.screen()
    home.start_session("Fix the upload", "sol")
    first = home.client("Fix the upload")
    me.tap("Fix the upload")
    home.front("Fix the upload")
    home.set("slow", 4)
    until(lambda: any(r["pid"] != first["pid"] and "developer_instructions" in str(r["args"]) for r in home.calls("called")), "no other client starts", 45)
    home.app.type("and look at")
    until(lambda: home.client(str(first["pid"]))["typed"], "the draft doesn't arrive in the session", 20)
    home.check(home.client(str(first["pid"]))["typed"] == "and look at", "the draft isn't whole")
    home.front("and look at", picture="draft")
    until(lambda: len(home.clients()) == 1, "the replacement still runs")


@journey("limit.wait", "missions.wait", "usage.line", limit=150)
def no_login(home):
    """Every login is used up for hours. One item says until when, and the session names the first reset of them all."""
    home.login("claude")
    home.login("codex", five=100, five_resets=4)
    home.begin()
    home.plan(**{"Fix the upload": [["work", 1], ["say", "The retry starts too early."], ["limit", 5 * 3600 - 600]]})
    me = home.screen()
    home.start_session("Fix the upload", "opus")
    first = home.client("Fix the upload")
    until(lambda: home.client(str(first["pid"]))["state"] == "limit", "it reaches no limit")
    home.act(do="login", id="claude:ana-example", act="read_again")
    me.sees("No login has room until")
    me.picture("empty")
    text = me.text()
    first_reset = re.search(r"No login has room until (\S+)", text)[1]
    home.check(first_reset in text.split("Codex ana", 1)[1][:80], f"the item says {first_reset}, and the row of Codex another time")
    row = text.split("Sessions Fix the upload", 1)[-1][:160]
    home.check(first_reset in row, f"the session doesn't name the first reset, {first_reset}: {row}", finding=62)
    me.tap("Fix the upload")
    shown = home.front("again", picture="pane")
    home.check("mission reserve" not in shown, "the pane offers the reserve for missions, and there is none", finding=67)
    home.check("harness" not in shown, "the pane says “harness” where the screen says “login”", finding=67)
