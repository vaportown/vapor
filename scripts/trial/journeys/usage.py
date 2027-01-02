# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""What the logins have left, in which order Vapor uses them, and what a person can do with one."""
import json, re, sqlite3, time

from home import comes, until
from journeys import journey

DAY = 86400
# How the row of a login begins. Its name also stands beside a session and at the foot.
ROW = "      {} "


@journey("usage.order", "usage.login", "usage.actions", limit=150)
def two_logins(home):
    """The login whose week ends first goes first. When it runs out, new sessions use the other one."""
    home.login("claude", five=20, week=60, week_resets=100)
    ben = home.login("claude", "ben@example.com", ".claude-ben", five=10, week=30, week_resets=30)
    home.begin()
    home.vapor("harness", "add", "--provider", "claude", "--config-dir", str(ben), "--email", "ben@example.com")
    home.wait_for_logins(2)
    me = home.screen()
    me.sees(" ana ", " ben ", "next up")
    me.misses("not read")
    text = me.text(54)
    logins = text.rsplit("USAGE", 1)[1]
    home.check(logins.index(" ben ") < logins.index(" ana "), "the login that resets first isn't the first one")
    home.check(logins.index(" ben ") < logins.index("next up") < logins.index(" ana "), "the login that resets first isn't the next one")
    me.picture("both")
    home.start_session("Fix the upload", "opus")
    home.check("ben" in str(home.client("Fix the upload")["login"]), "it didn't start with the login that resets first")
    me.tap(ROW.format("ben"), row=-1, cols=54)
    me.sees("Read again", "70% left")
    me.misses("Hold…", "Pause…", "Resume this login?")
    me.picture("opened")
    home.meter(ben, week=100)
    me.tap("Read again")
    until(lambda: next(row for row in json.loads(home.ask("/v1/snapshot"))["accounts"] if "ben" in row["id"])["usage"]["weekly"]["used"] == 10000,
          "the second reading never showed an empty week", 60)
    home.start_session("Name the page", "opus")
    home.check("ana" in str(home.client("Name the page")["login"]), "it started with a login that ran out")
    home.check("ben" in str(home.client("Fix the upload")["login"]), "a second reading moved the open session")


def history(home, *logins):
    """Eight days of made-up readings, a reading for each half hour in which somebody works. The daemon must be stopped.
    `logins` are (ID, hours until the week resets, percent of it used)."""
    # Vapor counts a new login from its first reading on, but one that it has read before from its first saved reading.
    file = home.root / ".config/vapor/pool.json"
    pool = json.loads(file.read_text())
    pool["metadata"].pop("usage_plans", None)
    file.write_text(json.dumps(pool))
    db, now = sqlite3.connect(home.root / ".local/share/vapor/vapor.db"), int(time.time())
    with db:
        db.execute("delete from usage_readings")
        for login, resets, used in logins:
            ends = now + int(resets * 3600)
            for begin, end, total in ((ends - 14 * DAY, ends - 7 * DAY, 80), (ends - 7 * DAY, now - 200, used)):
                # End each workday at the trial's clock. The rate column needs
                # use in the last three hours, even if the trial runs at night.
                times = [t for t in range(max(begin, now - 8 * DAY), end, 1800) if (now - t) % DAY < DAY // 2]
                for n, at in enumerate(times):
                    db.execute("insert into usage_readings values (?,?,?,?,?,?,?,?)",
                               (login, at, at + 1740, round(100 * total * (n + 1) / len(times)), begin + 7 * DAY, 7 * DAY, None, None))
    db.close()


@journey("usage.line", "usage.forecast", limit=120)
def one_week(home):
    """The panel with a week behind it: the login lasts until its reset, or it runs out before. The heading and the login's row both say so."""
    week(home, "claude")


@journey("usage.line", "usage.forecast", "usage.login", limit=120, new=True)
def grok_week(home):
    """The weekly Grok plan shows the unused allowance and predicts a pause when that week runs out."""
    week(home, "grok")


def week(home, client):
    login = f"{client}:ana-example"
    day = r"(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun)"
    hour = r"\d{1,2}(?::\d{2})?(?:am|pm)"
    # The caption can wrap below the balance. Its pause starts at the limit and ends at the reset.
    pause = rf"limit ~((?:{day} )?{hour}).*Sessions may pause \1–{day} {hour}"
    for name, resets, used, words, heading in (
        ("lasts", 30, 60, rf"\bresets {day}\b", r"(\d+)% expires \w"),
        ("runs-out", 120, 75, "empty ~", pause),
    ):
        home.login(client, week=used, week_resets=resets, five=20)
        if name == "lasts":
            home.begin()
            home.wait_for_logins(1)
        home.stop("vapord")
        history(home, (login, resets, used))
        home.start_daemon()
        home.act(do="login", id=login, act="read_again")
        me = home.screen(name)
        me.sees(" ana ", "%/h")
        until(lambda: any(" ana " in row and re.search(words, row) for row in me.rows()),
              lambda: f"the login should say {words!r} on {me.text()}")
        me.picture(name)

        def line():
            return me.text(54).partition("USAGE")[2].partition("Login")[0].strip()
        said = until(lambda: re.search(heading, line()), lambda: f"the heading says: {line()}")
        home.say(line())
        if name == "lasts":
            home.check(0 < int(said[1]) <= 100 - used, f"it says {said[0]}, and only {100 - used}% are left")
        me.tap(ROW.format("ana"), row=-1, cols=54)
        me.sees(f"{100 - used}% left")
        me.end()


@journey("settings.now", limit=90)
def settings(home):
    """In a pane of 80 by 24 the person opens Usage and changes two settings. Vapor applies both at once."""
    home.login("claude")
    home.window = (80, 24)
    home.begin()
    me = home.screen()
    me.size(*home.window)
    me.tap("USAGE")
    me.sees(" ana ", "Add a login…")
    me.tap("Settings", row=-1)
    me.sees("New sessions", "close")
    me.picture("settings")
    me.key("end")
    me.sees("[✓] Renew sign-ins")
    me.tap("Renew sign-ins")
    me.sees("[ ] Renew sign-ins", "Enter turn on")
    me.key("home")
    me.tap("New sessions")
    me.sees("Default effort Best")
    me.tap("Default effort")
    me.sees("(•) Best", "( ) Balanced", "Models use medium effort when available.")
    me.tap("Balanced")
    me.sees("Default effort Balanced")
    # The save confirmation can repeat “Default effort” above the menu.
    me.tap("Default effort", row=-1)
    me.sees("(•) Balanced", "( ) Best")
    me.picture("changed")
    said = home.vapor("settings")
    home.check("on renew-sign-ins" not in " ".join(said.split()) and "Balanced" in said, f"`vapor settings` says {said}")
    me.key("esc", "esc", "esc")
    me.sees(" ana ", "Add a login…")


@journey("limit.other-client", "settings.now", limit=150, new=True)
def paid_choice(home):
    """Cancel an offer, choose a weekly amount, then turn paid fallback on and off."""
    home.login("codex")
    # Only the synthetic connection ID is present. The test never signs in or sends a prompt.
    root = home.root / ".local/share/vapor-opencode"
    root.mkdir(parents=True, mode=0o700, exist_ok=True)
    account = root / "allowance.json"
    account.touch(mode=0o600, exist_ok=False)
    account.write_text(json.dumps({
        "version": 1, "week": 0, "next": 1, "connection": "ac" * 16,
        "limit": None, "spent": 0, "pending": None, "last": None, "paused": False,
    }))
    home.window = (80, 30)
    home.begin()
    home.wait_for_logins(1)

    def verify(enabled, limit):
        state = json.loads(home.vapor("opencode", "status", "--json"))
        allowance = json.loads(account.read_text())
        home.check(state["paid_fallback"] is enabled, "unexpected consent")
        home.check(state["weekly_limit_set"] is (limit is not None), "unexpected allowance")
        home.check(allowance["limit"] == limit and allowance["spent"] == 0 and allowance["pending"] is None, "unexpected charge or weekly amount")

    verify(False, None)
    me = home.screen()
    me.size(*home.window)
    me.sees("Astra")
    me.key("f4", "n")
    me.sees("Paid fallback", "Weekly limit", "No limit")
    me.tap("Paid fallback", row=-1)
    me.sees("Off · Wait for a subscription", "Mistral 5 Flash")
    me.tap("Mistral 5 Flash", row=-1)
    me.sees("$10/week", "Mistral 5 Flash", "Esc cancel")
    me.picture("decline")
    me.key("esc", "esc")
    me.sees("Weekly limit")
    verify(False, None)
    me.tap("Weekly limit", row=-1)
    me.sees("Suggested limit", "$10 per week")
    me.type("0")
    me.key("enter")
    me.sees("positive USD amount")
    verify(False, None)
    me.key("backspace")
    me.paste("$7.25")
    me.key("enter")
    me.sees("Set weekly limit to $7.25?", "Paid fallback stays off.")
    me.key("enter")
    me.sees("limit set to $7.25")
    verify(False, 7_250_000_000)
    me.tap("Paid fallback", row=-1)
    me.sees("Mistral 5 Flash")
    me.tap("Mistral 5 Flash", row=-1)
    me.sees("$7.25/week")
    me.size(40, 24)
    me.sees("$7.25/week", "automatically", "Mistral 5 Flash", "Esc cancel")
    me.picture("choice")
    me.key("enter")
    me.sees("Paid fallback on.")
    verify(True, 7_250_000_000)
    me.end()

    again = home.screen("again")
    again.size(120, 36)
    again.sees("Astra")
    again.key("f4", "n")
    again.sees("Paid fallback", "On · OpenCode", "$7.25")
    again.tap("Paid fallback", row=-1)
    again.sees("Off · Wait for a subscription")
    again.tap("Off · Wait for a subscription")
    again.sees("Paid fallback off.", "$7.25")
    verify(False, 7_250_000_000)
    again.picture("disabled")


@journey("usage.actions", limit=150)
def free_reset(home):
    """The person has turned off that Vapor claims resets. Vapor asks before the week is used up, and one tap claims the reset."""
    home.free_reset(home.login("claude", week=99, week_resets=60))
    home.begin()
    home.vapor("settings", "claim-resets", "off")
    home.stop("vapord")
    home.start_daemon()
    me = home.screen()
    me.sees("has a free reset until", "Claim it", "Dismiss", within=60)
    me.picture("asks")
    home.check(not home.calls("reset claimed"), "it claimed the reset without asking")
    me.tap("Claim it", row=1)
    me.misses("has a free reset", within=60)
    me.tap(ROW.format("ana"), row=-1, cols=54)
    home.check(comes(lambda: "100% left" in me.text(), 45), "the login has no numbers after the claimed reset, because Claude’s week keeps its end")
    me.picture("claimed")
    home.check(len(home.calls("reset claimed")) == 1, f"it was claimed {len(home.calls('reset claimed'))} times")


@journey("usage.actions", "limit.claim", limit=150, new=True)
def reset_sign_in(home):
    """Claude Code knows the login. The person signs in to its missing browser profile and finds no reset."""
    folder = home.login("claude", week=99, week_resets=60, web_signed_in=False)
    home.free_reset(folder)
    home.begin()
    home.vapor("harness", "add", "--provider", "claude", "--email", "ana@example.com")
    home.vapor("harness", "import")
    rows = json.loads(home.ask("/v1/snapshot"))["accounts"]
    home.check([r["id"] for r in rows] == ["claude:ana-example"], "the same login got another browser profile")
    me = home.screen()
    me.sees("may have a free reset", "claude:ana-example", "Open Claude", "Dismiss", within=60)
    me.picture("signed-out")

    def warnings():
        pending = json.loads(home.ask("/v2/notifications"))["notifications"]
        return [item["id"] for item in pending if item["key"] == "claude-reset:claude:ana-example"]

    before = warnings()
    home.check(len(before) == 1, "there should be one warning for this login")
    for width in (40, 60, 80):
        me.size(width, 36)
        me.act("reads the profile name")
        me.sees("claude:ana-example", "Read again")
        me.sees("Open Claude", "Dismiss")
        me.picture("warning")
    me.size(99, 60)
    home.check(not home.calls("window shown"), "a background check opened a browser window")
    me.tap("Open Claude")
    opened = until(lambda: home.calls("window shown"), "the warning didn't open Vapor Browser")
    home.check(len(opened) == 1 and opened[0]["profile"] == "claude:ana-example"
               and opened[0]["url"] == "https://claude.ai/settings/usage", "the wrong profile or page opened")
    me.tap("Open Claude")
    until(lambda: len(home.calls("window shown")) == 2, "the warning didn't bring the page back")
    home.check(home.calls("window shown")[1]["tab"] == opened[0]["tab"], "the second press opened a different page")
    home.check(warnings() == before, "opening the window dismissed the warning")
    home.meter(folder, web_signed_in=True, free=None)
    me.tap(ROW.format("ana"), row=-1, cols=54)
    me.tap("Read again", row=-1)
    until(lambda: not warnings(), "the warning stayed after signing in", 60)
    me.key("esc")
    me.act("checks the queue")
    me.misses("may have a free reset", "Open Claude", within=60)
    home.check(not home.calls("reset claimed"), "opening the browser claimed a reset")
    me.picture("signed-in")


@journey("queue.next", "queue.changed", "screen.letters", limit=180, new=True)
def renew_sign_in(home):
    """Claude asks for a code. Return to the waiting page, cancel, and finish a second attempt."""
    expires = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + DAY))
    folder = home.login("claude", web_signed_in=False, expires=expires)
    home.browser(folder)
    home.begin()
    me = home.screen()
    me.sees("Renew sign-in", within=60)
    home.check(not home.calls("window shown"), "the automatic renewal showed a sign-in window")
    me.tap("Renew sign-in")
    me.sees("Open browser", "Cancel sign-in", within=45)
    for width in (40, 60, 80, 140):
        me.size(width, 36)
        me.act("reads where to enter a code")
        me.sees("code", "Vapor Browser", "Open browser", "Cancel sign-in", "ends in")
        me.picture("waiting")
    me.size(27, 12)
    me.sees("Use Vapor Browser.", "Open browser", "Cancel sign-in", "Next")
    me.picture("short")
    me.paste("sample-pin")
    me.sees("Use the sign-in page.", "Open browser", "Cancel sign-in")
    me.misses("sample-pin")
    me.picture("after-paste")
    me.tap("Open browser")
    until(lambda: len(home.calls("window shown")) >= 2, "the sign-in didn't come forward")
    me.sees("Finish signing in.", "Open browser", "Cancel sign-in")
    shown = home.calls("window shown")
    home.check(shown[0]["focus"] is False, "the first request interrupted typing")
    home.check(len(shown) == 2 and shown[0]["tab"] == shown[1]["tab"] and shown[1]["focus"] is True,
               "the second press didn't focus the original tab")
    home.check(len(home.calls("renewal")) == 1, "the second press started another renewal")
    me.size(140, 36)
    me.paste("sample-pin")
    me.sees("Enter codes on the sign-in page")
    me.misses("sample-pin")
    home.meter(folder, email_step="codeField")
    for width in (40, 60, 80, 140):
        me.size(width, 36)
        me.act("reads where to paste the code")
        me.sees("Enter code…", "Enter verification code", "another browser", "Cancel sign-in")
        me.misses("sample-pin")
        me.picture("field")
    home.check(not home.calls("code field focused"), "a page change took the keyboard")
    me.tap("Enter code…")
    until(lambda: home.calls("code field focused"), "the browser didn't focus the verification field")
    home.check([call["tab"] for call in home.calls("code field focused")] == [shown[0]["tab"]], "wrong sign-in tab")
    home.meter(folder, email_step="codeShown")
    me.sees("Copy code", "Back", "Continue with email", "Open browser", "Cancel sign-in")
    me.misses("Enter code…")
    me.picture("link")
    home.check(len(home.calls("window shown")) == 3, "a redirect raised the sign-in window")
    me.size(27, 12)
    me.sees("Copy code", "Back", "Open browser", "Cancel sign-in", "Next")
    me.picture("small-link")
    me.tap("Open browser")
    until(lambda: len(home.calls("window shown")) >= 4, "the link didn't reopen")
    home.check(home.calls("window shown")[-1]["tab"] == shown[0]["tab"], "the link opened in another tab")
    home.check(len(home.calls("code field focused")) == 1, "the link offered a field")
    me.size(140, 36)
    home.meter(folder, email_step="emailForm")
    me.sees("Continue with email", "newest", "Open browser", "Cancel sign-in")
    me.misses("Back", "Enter code…")
    me.picture("email-again")
    home.meter(folder, email_step="codeField")
    me.sees("Enter code…")
    me.size(27, 12)
    me.sees("Enter code…", "Cancel sign-in")
    me.paste("sample-pin")
    me.sees("Use the sign-in page.", "Enter code…", "Cancel sign-in")
    me.misses("sample-pin")
    me.key("left")
    me.sees("Enter code…", "↵ open")
    me.picture("small-field")
    me.key("enter")
    until(lambda: len(home.calls("code field focused")) >= 2, "the small screen didn't return to the field")
    home.check(home.calls("code field focused")[-1]["tab"] == shown[0]["tab"], "the return changed tabs")
    home.check(len(home.calls("renewal")) == 1, "the page change started a second login")
    me.size(140, 36)
    me.tap("Cancel sign-in")
    me.sees("cancelled", "Renew sign-in", "Use Claude Code…")
    me.picture("cancelled")
    home.check(not home.calls("authorized"), "cancelling approved the sign-in")
    home.meter(folder, email_step=None)
    me.tap("Renew sign-in")
    me.sees("Open browser", within=45)
    last = home.calls("window shown")[-1]["tab"]
    home.check(last != shown[0]["tab"], "the new sign-in reused a cancelled request")
    home.meter(folder, web_signed_in=True)
    until(lambda: home.calls("authorized"), "Claude didn't finish signing in")
    me.misses("Open browser", "Renew sign-in", "Cancel sign-in", "Follow the steps", within=60)
    home.check([step["tab"] for step in home.calls("authorized")] == [last], "unexpected authorization")
    home.check([step["tab"] for step in home.calls("tab closed")].count(last) == 1, "the page stayed open")
    me.picture("renewed")


@journey("queue.next", "queue.changed", "usage.actions", limit=180, new=True)
def interrupted_sign_in(home):
    """After a service restart the old browser action is gone. Finish in Claude Code's own pane."""
    expires = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + DAY))
    folder = home.login("claude", web_signed_in=False, expires=expires)
    home.browser(folder)
    home.begin()
    home.vapor("settings", "renew-sign-ins", "off")
    me = home.screen()
    me.sees("Renew sign-in", within=60)
    me.tap("Renew sign-in")
    me.sees("Open browser", "Cancel sign-in", within=45)
    home.stop("vapord")
    me.sees("The daemon isn't running")
    home.start_daemon()
    me.misses("The daemon isn't running", "Open browser", "Cancel sign-in", within=45)
    me.size(40, 36)
    me.act("returns after a restart")
    me.sees("Renew sign-in", "Use Claude Code…")
    me.misses("Follow the steps")
    me.picture("after-restart")
    home.set("sign-ins", [{"expires": "2099-01-01T00:00:00Z"}])
    me.tap("Use Claude Code…")
    home.front("Paste code here", "Enter that code on the sign-in page", within=30)
    waiting = home.app.front_tab()
    me.tap("Renew sign-in")
    home.front("Paste code here", within=20)
    home.check(home.app.front_tab() == waiting, "Renew sign-in didn't return to Claude Code")
    home.app.key("enter")
    me.misses("Renew sign-in", "Use Claude Code…", within=60)
    home.check(len(home.calls("renewal")) == 1, "opening Claude Code launched another browser renewal")
    home.check(not home.calls("authorized"), "the interrupted attempt authorized a login")


@journey("usage.actions", limit=150)
def one_sign_in(home):
    """A sign-in waits for the person while Vapor's service starts again. The same button goes on with it and opens no second one."""
    home.login("claude")
    home.begin()
    home.stop("vapord")
    home.meter("claude", signed_in=False)
    home.start_daemon()  # It looks at every login when it starts.
    me = home.screen()

    def press():
        me.sees(" ana ", "signed out", within=40)
        if "Sign in again…" not in me.text():
            me.tap(" ana ", row=-1)
        me.tap("Sign in again…")
        home.front("Paste code here", within=30)
        return home.app.front_tab()
    waits = press()
    home.stop("vapord")
    me.sees("The daemon isn't running")
    home.start_daemon()
    me.misses("The daemon isn't running")
    home.check(press() == waits, "the second press brought another tab forward")

    def open_now():
        return [name for _, _, tabs in home.app.tree() for _, name, _ in tabs if name.startswith("Sign in to")]
    home.check(len(open_now()) == 1, f"the sign-ins in Rex are {open_now()}")
    home.app.key("enter")
    home.check(comes(lambda: not open_now(), 15), "the finished sign-in stays open")
    me.misses("signed out", within=60)
