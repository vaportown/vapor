# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""The list of sessions: its counts, order, search, Rex tabs, and chapters."""
import json, sqlite3, time

from home import Miss, choice, comes, until
from journeys import journey


@journey("sessions.count", "sessions.search", "sessions.rex-untouched", "sessions.open", limit=200)
def in_the_list(home):
    """Open the middle tab and keep its place while a different session asks for permission."""
    home.login("claude")
    home.login("codex")
    home.approvals("off")
    # Keep the whole session list in one column, including while searching.
    home.window = (74, 60)
    home.begin()
    home.plan(**{"Sort the photos": [["work", 900]]})
    me = home.screen()
    home.wait_for_logins(2)
    home.app.open("groceries", ["sh"], home.root / "work", group="Notes")

    def own():
        return [(name, [tab for _, tab, _ in tabs]) for _, name, tabs in home.app.tree() if name in ("Mine", "Notes")]
    before = own()
    for prompt, model, folder in (("Name the page", "sol", "atlas"), ("Rotate the keys", "sonnet", "oak"),
                                  ("Sort the photos", "opus", "zoo")):
        home.start_session(prompt, model, folder=folder)
    me.sees("1 working", "2 idle")
    me.key("ctrl+f")
    titles = ["Name the page", "Rotate the keys", "Sort the photos"]

    def tabs():
        return [title for _, name, group in home.app.tree() if name == "◎ Sessions"
                for _, title, _ in group]

    def shown():
        # A permission card above the list repeats the session title.
        rows = iter(me.rows())
        next((row for row in rows if "SESSIONS" in row[:52]), None)
        return [title for line in rows for title in titles if title in line[:52]]

    def ordered(expected):
        until(lambda: shown() == expected and tabs() == titles,
              lambda: f"Vapor shows {shown()}, expected {expected}. Rex shows {tabs()}, expected {titles}")

    ordered(titles)
    me.picture("all")
    me.key("tab", "shift+tab")
    home.check(shown() == titles, "Tab or Shift+Tab changed the session list")
    me.key("ctrl+f")
    me.type("keys")
    until(lambda: shown() == ["Rotate the keys"], lambda: f"Search shows {shown()}")
    home.check(tabs() == titles, "Search moved the tabs in Rex")
    me.picture("found")
    me.key("enter", "ctrl+r")
    home.front("Rotate the keys", "Done.")
    active = home.app.front_tab()
    home.tell("Sort the photos", "steps", steps=[["run", "ls photos", "List the photos"]])
    until(lambda: home.client("Sort the photos")["state"] == "menu", "The client didn't ask")
    home.check(home.app.front_tab() == active, "The request took focus from the session")
    me.key("esc", "esc")
    me.sees("1 needs you", "2 idle")
    ordered(["Sort the photos", "Name the page", "Rotate the keys"])
    me.picture("needs-you")
    home.check(own() == before, f"the person's own groups were {before} and are {own()}")
    home.check(len(home.app.tree()) <= 5, f"Vapor made more than three groups: {[name for _, name, _ in home.app.tree()]}")


@journey("sessions.open", "sessions.reopen", "sessions.rex-untouched", limit=150, new=True)
def archive_from_detail(home):
    """Archive an idle session without visiting its pane, then reopen its conversation."""
    home.login("codex")
    home.window = (60, 42)
    home.plan(**{"Sort the photos": [["work", 900]]})
    home.begin()
    me = home.screen()
    home.wait_for_logins(1)
    home.start_session("Sort the photos", "sol")
    finished = home.start_session("Name the page", "sol")
    me.sees("1 idle", "1 working")
    first = home.client("Name the page")
    other = home.client("Sort the photos")

    def panes():
        return {block for _, _, tabs in home.app.tree() for _, _, blocks in tabs for block, _ in blocks}

    before = panes()
    target = next(t["rex_block"] for t in json.loads(home.ask("/v1/tasks")) if t["id"] == finished)
    home.check(target in before, "Rex has no pane for the finished session")
    me.tap("Name the page")
    me.sees("Latest", "Open in Rex", "Idle", "Archive")
    me.picture("detail")
    me.tap("Archive")
    me.sees("1 closed in the last 7 days", "1 working")
    me.picture("closed")
    home.check(home.app.front_tab() == me.tab, "Archive took focus away from Vapor")
    home.check(panes() == before - {target}, "Archive must close only the finished session’s pane")
    home.check(home.client("Sort the photos")["pid"] == other["pid"], "Archive changed the working session")
    me.tap("1 closed")
    me.sees("Closed", "Name the page")
    me.tap("Name the page")
    until(lambda: any(c["id"] == first["id"] and c["pid"] != first["pid"] for c in home.clients()),
          "The closed conversation didn't reopen")


@journey("screen.select", "screen.tap", "sessions.open", limit=100, new=True)
def copy_an_answer(home):
    """A command that needs several rows in an answer reaches the clipboard as one line, and a drag over a row of the list opens nothing."""
    command = "./deploy --region eu-west-1 --from release/2026-12 --wait 900 --write-log-to /var/tmp/deploy/2026-12-29.log"
    home.login("claude")
    home.window = (60, 42)
    home.plan(**{"Write the deploy": [["say", f"This one waits for the queue:\n\n    {command}\n\nRun it from the root."]]})
    home.begin()
    me = home.screen()
    home.wait_for_logins(1)
    home.start_session("Write the deploy command", "opus")
    me.sees("1 idle", "Write the deploy command")
    me.select("the deploy")
    me.copied("the deploy")
    me.sees("Copied 10 letters")
    home.check("Open in Rex" not in me.text(), "a drag over the row opened the session")
    me.picture("row")
    me.tap("Write the deploy command")
    me.sees("Open in Rex", "Idle", "Run it from the root.")
    me.select("./deploy", to="12-29.log")
    me.copied(command)
    me.sees(f"Copied {len(command)} letters")
    me.picture("answer")
    me.key("esc")
    me.misses("Copied")
    me.sees("Open in Rex")


def price(home, provider, release):
    """Ask Trail for the cost of the counts the stand-in reports for a summary."""
    trail = str(next(home.bin.glob("vapor-trail*")))
    usage = dict(provider=provider, model=release, input=1200, output=90, cache_read=0, cache_write=0)
    receipt = home.run(trail, "helper-receipt", text=json.dumps(usage))
    home.check(receipt.returncode == 0, f"Trail could not price {release}. {receipt.stderr}")
    return json.loads(receipt.stdout)["microfuel"]


def begin_chapters(home, window):
    # An immediate resize can race the first pane size. Open at the size we need first.
    home.window = window
    home.begin()


@journey("sessions.chapters", limit=200)
def chapters(home):
    """Sonnet writes a chapter even when Trail only has a price for an earlier Sonnet."""
    # Indexing an unpriced model can refresh Trail's rates midway through the journey.
    home.env.update(VAPOR_TRAIL_OFFLINE="1", VAPOR_TRAIL_NO_CACHE="1")
    # Trail 0.6.17 prices 5.5. Keep testing the next release when it learns 5.6.
    release = "claude-sonnet-5-5"
    amount = price(home, "anthropic", release)
    home.check(amount, f"Trail has no price for {release}")
    for minor in range(6, 100):
        model = f"claude-sonnet-5-{minor}"
        newer = price(home, "anthropic", model)
        if newer is None:
            break
        release, amount = model, newer
    else:
        raise Miss("The trial needs a Sonnet release without a price")

    home.login("claude", models={"sonnet": model})
    begin_chapters(home, (156, 60))
    database = home.root / ".local/share/vapor/vapor.db"
    # An older screen can say yes without naming any other reader.
    home.act(do="set", to={"summarize-sessions": True})
    with sqlite3.connect(database) as store:
        before = store.execute("SELECT epoch, since FROM automatic_summaries").fetchone()
        home.check(not store.execute("SELECT 1 FROM automatic_summary_fallbacks").fetchone(),
                   "the old answer allowed another reader")
    home.act(do="set", to={"summarize-with-claude-codex-antigravity": True})
    with sqlite3.connect(database) as store:
        after = store.execute(
            "SELECT epoch, since, destinations FROM automatic_summaries "
            "JOIN automatic_summary_fallbacks USING(host, epoch)"
        ).fetchone()
    home.check(before and after and after[:2] == (before[0] + 1, before[1])
               and json.loads(after[2]) == ["codex", "helium"],
               f"the new answer should add only Codex and Helium, got {after}")
    time.sleep(2)  # Vapor leaves out what began before the yes, and it counts in whole seconds.
    home.plan(**{"Fix the upload": [["work", 2], ["say", "The retry starts before the lock is released."]]})
    me = home.screen()
    me.size(*home.window)
    home.start_session("Fix the upload", "opus")
    me.sees("1 idle")
    summaries = comes(lambda: home.calls("summary"), 90)
    if not summaries:
        with sqlite3.connect(database) as store:
            rows = {t: store.execute(f"SELECT * FROM {t}").fetchall() for t in ("automatic_summaries", "automatic_summary_options", "automatic_summary_queue")}
        home.picture("why-not", json.dumps(rows))
        raise Miss(f"Nobody asks Sonnet for a summary (finding 77). Last check {rows['automatic_summary_options']}")
    summary = summaries[0]
    args = next(call["args"] for call in home.calls("called") if call["pid"] == summary["pid"])
    used, _ = choice(args)
    home.check(used == model, f"Vapor asked {used} to write the chapter instead of {model}")
    me.sees(summary["answer"]["chapter_title"], within=40)
    me.picture("chapter")

    with sqlite3.connect(database) as store:
        charges = store.execute("SELECT model, amount FROM mission_digest_calls WHERE mission='automatic-summaries'").fetchall()
        daily, = store.execute("SELECT daily FROM automatic_summaries").fetchone()
    home.check(charges == [(model, amount)], f"Trail priced {release} at {amount} microfuel, but Vapor recorded {charges}")
    home.check(daily == 20_000_000, f"the daily limit changed to {daily} microfuel")
    home.say(f"{model} wrote the chapter. Vapor counted {amount} microfuel at the price of {release}.")


@journey("sessions.chapters", "sessions.search", limit=360, new=True)
def titles(home):
    """The list, pane, and tab take a draft, the first chapter, and the next chapter."""
    home.env.update(VAPOR_TRAIL_OFFLINE="1", VAPOR_TRAIL_NO_CACHE="1")
    home.login("claude", chapters={
        "1": dict(chapter_title="Mobile upload retries"),
        "2": dict(chapter_title="Upload verification"),
        "3": dict(chapter_title="Release notes", starts_chapter=True,
                  finalized_chapter=dict(title="Upload reliability", summary="Uploads retry and tests pass.")),
    })
    begin_chapters(home, (156, 60))
    home.act(do="set", to={"summarize-sessions": True}, confirm=True)
    time.sleep(2)  # Start after the second in which summaries were allowed.
    first = "i wanna look into the best way to speed up image uploads on mobile"
    follow, change = "Test the upload again", "Draft release notes"
    home.plan(**{first: [["work", 900]], follow: [["work", 2], ["say", "The retry tests pass."]],
                 change: [["work", 2], ["say", "The notes mention the upload fix."]]})
    me = home.screen()
    me.size(*home.window)
    home.start_session(first, "opus")

    def labels():
        return [(tab, label) for _, _, tabs in home.app.tree() for _, tab, panes in tabs for _, label in panes]

    def titled(title, picture):
        me.sees(title, within=40)
        until(lambda: (title, title) in labels(), lambda: f"Expected {title} in Rex, saw {labels()}", 40)
        me.picture(picture)

    database = home.root / ".local/share/vapor/vapor.db"

    def missing(turn):
        with sqlite3.connect(database) as store:
            issue = store.execute("SELECT last_issue FROM automatic_summary_options").fetchone()
            queued = store.execute("SELECT attempts, due FROM automatic_summary_queue").fetchall()
        return f"Missing summary for turn {turn}. Last issue {issue}, pending checks {queued}"

    titled("Speed up image uploads on mobile", "draft")
    until(lambda: home.client(first)["state"] == "work", "The first turn did not start")
    me.sees("1 working")
    home.check(not home.calls("summary"), "A writer received an unfinished turn")
    home.tell(first, "steps", steps=[["say", "The upload queue retries failed images."]])
    me.sees("1 idle")
    until(lambda: home.calls("summary"), lambda: missing(1), 95)
    titled("Mobile upload retries", "first")
    for turn, request, title in [(2, follow, "Mobile upload retries"), (3, change, "Release notes")]:
        home.tell(first, "type", text=request)
        home.tell(first, "key", key="enter")
        until(lambda: len(home.calls("summary")) >= turn, lambda: missing(turn), 95)
        # Search must have the new summary before we check that a follow-up kept the title.
        until(lambda: f"Finished {request}" in home.vapor("search", title), f"Turn {turn} absent from search", 35)
        titled(title, f"turn-{turn}")
    for cols in (40, 60, 80, 240):
        me.size(cols, 28)
        me.sees("Release notes")
        me.picture("chapter")
    with sqlite3.connect(database) as store:
        charges, = store.execute("SELECT count(*) FROM mission_digest_calls WHERE mission='automatic-summaries'").fetchone()
    home.check(len(home.calls("summary")) == charges == 3, f"Expected one call and charge per turn, saw {charges} charges")


@journey("sessions.chapters", limit=200)
def codex_chapter(home):
    """Without a Claude login, the free Codex login writes the chapter with Terra."""
    home.env.update(VAPOR_TRAIL_OFFLINE="1", VAPOR_TRAIL_NO_CACHE="1")
    # Distinct titles tell us which login wrote the chapter.
    home.login("codex", chapter_title="Upload tests", week_resets=30)
    ben = home.login("codex", "ben@example.com", ".codex-ben", chapter_title="Upload checks")
    begin_chapters(home, (80, 24))
    home.vapor("harness", "add", "--provider", "codex", "--config-dir", str(ben), "--email", "ben@example.com")
    me = home.screen()
    me.size(*home.window)
    me.tap("USAGE")

    def both_logins():
        # Rex can show the Codex icon in place of the client name.
        usage = me.text().rpartition("USAGE")[2]
        return " ana " in usage and " ben " in usage

    until(both_logins, "Usage did not show both Codex logins")
    # Rex's Remote Control hint can also mention Settings above the usage panel.
    me.tap("Settings", row=-1)
    # At 80 by 24 the price can be below the fold. Read it before opting in.
    me.sees("SETTINGS")
    me.key("end")
    me.sees("[ ] Summarize sessions", "Claude, Codex, or", "Antigravity, at most 20 cents a day.")
    me.picture("readers")
    me.tap("Summarize sessions")
    me.sees("[✓] Summarize sessions", "[ ] Close finished sessions")
    me.key("esc", "esc")
    me.size(156, 60)
    time.sleep(2)  # The session must start after the second the person said yes.
    home.plan(**{"Check the upload": [["work", 2], ["say", "The upload retries after the lock is released."]]})
    home.start_session("Check the upload", "sol")
    busy = home.client("Check the upload")["login"]
    expected = {"ana@example.com": "Upload checks", "ben@example.com": "Upload tests"}[busy]
    me.sees("1 idle")
    database = home.root / ".local/share/vapor/vapor.db"
    if not comes(lambda: expected in me.text(), 100):
        with sqlite3.connect(database) as store:
            issue = store.execute("SELECT last_issue FROM automatic_summary_options").fetchone()
        raise Miss(f"No “{expected}” from the idle Codex login. Last summary check {issue}")
    me.picture("terra")
    with sqlite3.connect(database) as store:
        charges = store.execute("SELECT model, amount FROM mission_digest_calls WHERE mission='automatic-summaries'").fetchall()
        daily, = store.execute("SELECT daily FROM automatic_summaries").fetchone()
    model = "gpt-6.2-terra"
    amount = price(home, "openai", model) or price(home, "openai", "gpt-6.1-terra")
    home.check(amount and charges == [(model, amount)], f"Expected one Terra charge of {amount} microfuel, got {charges}")
    home.check(daily == 20_000_000, f"the daily limit changed to {daily} microfuel")
    home.say(f"Without Claude, {model} wrote the chapter for {amount} microfuel.")


@journey("sessions.chapters", limit=360, new=True)
def paid_credits(home):
    """The idle Codex login could spend paid credits. It gets no prompt, Settings says why, and the turn waits."""
    home.env.update(VAPOR_TRAIL_OFFLINE="1", VAPOR_TRAIL_NO_CACHE="1")
    paid = {"hasCredits": True, "unlimited": False, "balance": "1.25"}
    home.login("codex", credits=paid)
    ben = home.login("codex", "ben@example.com", ".codex-ben", credits=paid)
    begin_chapters(home, (80, 40))
    home.vapor("harness", "add", "--provider", "codex", "--config-dir", str(ben), "--email", "ben@example.com")
    home.wait_for_logins(2)
    home.act(do="set", to={"summarize-with-claude-codex-antigravity": True})
    time.sleep(2)  # The session must start after the second the person said yes.
    home.start_session("Check the upload", "sol")
    database = home.root / ".local/share/vapor/vapor.db"

    def store(query):
        with sqlite3.connect(database, timeout=20) as rows:
            return rows.execute(query).fetchall()

    def issue():
        return store("SELECT last_issue FROM automatic_summary_options")[0][0]

    def prompts():
        return store("SELECT count(*) FROM mission_digest_calls WHERE mission='automatic-summaries'")[0][0]

    until(lambda: issue() == "credits" or prompts(), lambda: f"Vapor stored “{issue()}” as the reason instead of the credits", 100)
    home.check(not prompts(), "A login with paid credits got a prompt")
    # Settings names the reason after an hour. Move the start of the wait back.
    store("UPDATE automatic_summary_queue SET queued=queued-3600")
    store("UPDATE automatic_summaries SET since=since-3600")
    me = home.screen()
    me.tap("Settings", row=-1)
    me.sees("could spend paid", "credits, and no other login can write.")
    me.picture("reason")
    for folder in ("codex", ".codex-ben"):
        home.meter(folder, credits=None)
    store("UPDATE automatic_summary_queue SET due=0")  # Don't wait a minute for the next try.
    until(lambda: not issue(), "The turn got no chapter after the credits were gone", 130)
    home.check(prompts() == 1, f"Expected one prompt for the chapter, saw {prompts()}")
