# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The list of sessions: its counts, filters, and search, what it leaves alone in Rex, and the chapters."""
import json, sqlite3, time

from home import Miss, choice, comes, until
from journeys import journey


@journey("sessions.count", "sessions.filter", "sessions.search", "sessions.rex-untouched", "sessions.open", limit=200)
def in_the_list(home):
    """Two sessions are done and one works, beside a group of the person's own."""
    home.login("claude")
    home.login("codex")
    home.begin()
    home.plan(**{"Sort the photos": [["work", 900]]})
    me = home.screen()
    home.app.open("groceries", ["sh"], home.root / "work", group="Notes")

    def own():
        return [(name, [tab for _, tab, _ in tabs]) for _, name, tabs in home.app.tree() if name in ("Mine", "Notes")]
    before = own()
    for prompt, model in (("Sort the photos", "opus"), ("Name the page", "sol"), ("Rotate the keys", "sonnet")):
        home.start_session(prompt, model)
    me.sees("1 working", "2 done")
    home.check("4 " not in me.text().split("1 working")[1][:12], "it counts a pane that holds no agent")
    me.key("ctrl+f")
    me.sees("Sort the photos", "Name the page", "Rotate the keys")
    me.picture("all")
    me.key("tab")
    me.misses("Name the page", "Rotate the keys")
    me.sees("Sort the photos")
    me.picture("working")
    me.key("tab")
    me.sees("Name the page", "Rotate the keys")
    me.misses("Sort the photos")
    me.picture("done")
    me.key("tab")  # Nothing is closed, so all of them come next.
    me.sees("Sort the photos", "Name the page", "Rotate the keys")
    me.type("keys")
    me.misses("Name the page", "Sort the photos")
    me.picture("found")
    me.key("enter")
    home.front("Rotate the keys", "Done.")
    home.check(own() == before, f"the person's own groups were {before} and are {own()}")
    home.check(len(home.app.tree()) <= 5, f"Vapor made more than three groups: {[name for _, name, _ in home.app.tree()]}")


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
    me.sees("1 done")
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
    me.sees("Codex ana", " ben ")
    me.tap("Settings")
    me.sees("[ ] Summarize sessions", "Claude, Codex, or", "Antigravity, at most 20 cents a day.")
    me.picture("readers")
    me.tap("Summarize sessions")
    me.sees("[✓] Summarize sessions")
    me.key("esc")
    me.size(156, 60)
    time.sleep(2)  # The session must start after the second the person said yes.
    home.plan(**{"Check the upload": [["work", 2], ["say", "The upload retries after the lock is released."]]})
    home.start_session("Check the upload", "sol")
    busy = home.client("Check the upload")["login"]
    expected = {"ana@example.com": "Upload checks", "ben@example.com": "Upload tests"}[busy]
    me.sees("1 done")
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


@journey(limit=120, new=True)
def long_message(home):
    """A message of more than 1,000 letters reaches a session at rest once and whole, although its client draws only a label for it."""
    home.login("claude")
    home.login("codex")
    home.begin()
    home.plan(**{name: [["say", "It is done."], ["wait"]] for name in ("Fix the upload", "Write the notes")})
    home.screen()
    long = "Look at every page that still has the old button. " * 21 + "Then stop."
    ids = {name: home.start_session(name, model) for name, model in (("Fix the upload", "opus"), ("Write the notes", "sol"))}
    at = {name: home.client(name)["pid"] for name in ids}

    def came(name):
        return [" ".join(call["prompt"].split()) for call in home.calls("prompt") if call["pid"] == at[name]][1:]
    for name, session in ids.items():
        home.vapor("msg", "send", session, long, "--mode", "main")
    for name in ids:
        until(lambda: came(name), lambda: f"the message for “{name}” doesn't arrive: {home.client(name)['typed'][:60]}", 40)
    home.check(not comes(lambda: any(len(came(name)) > 1 for name in ids), 5), "a message arrives twice")
    for name in ids:
        home.check(long in came(name)[0], f"“{name}” gets only {came(name)[0][:80]}")
