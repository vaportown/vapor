# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The list of sessions: its counts, filters, and search, what it leaves alone in Rex, and the chapters."""
import hashlib, json, sqlite3, time

from home import Miss, comes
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


@journey("sessions.chapters", limit=200)
def chapters(home):
    """With summaries on, the client writes a title and a chapter for the work, and the screen shows them."""
    home.login("claude")
    home.begin()
    home.act(do="summaries", on=True)
    time.sleep(2)  # Vapor leaves out what began before the yes, and it counts in whole seconds.
    home.plan(**{"Fix the upload": [["work", 2], ["say", "The retry starts before the lock is released."]]})
    me = home.screen()
    me.size(156, 60)
    home.start_session("Fix the upload", "opus")
    me.sees("1 done")
    if not comes(lambda: home.calls("summary"), 90):
        # The daemon keeps its reason in its own store. Trail says what it knows of the login and the model's price.
        with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as store:
            rows = {t: store.execute(f"SELECT * FROM {t}").fetchall() for t in ("automatic_summaries", "automatic_summary_options", "automatic_summary_queue")}
        trail = str(next(home.bin.glob("vapor-trail*")))
        key = hashlib.sha256(b"anthropic:" + json.dumps(["org-ana@example.com", "ana@example.com"], separators=(",", ":")).encode()).hexdigest()
        told = [home.run(trail, *args) for args in (["list"], ["forecast", "--account", key, "--fuel", "1", "--model", "claude-sonnet-5-2"])]
        home.picture("why-not", json.dumps(rows) + "".join(f"\n\n{t.args}\n{t.stdout}{t.stderr}" for t in told))
        raise Miss(f"nobody asks for a summary: {rows['automatic_summary_options']}")
    home.say("summary", home.calls("summary")[-1]["answer"])
    me.sees("Work on", within=40)
    me.picture("chapter")
