# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""A session reaches the usage limit of its login in the middle of its work."""
import json
import re
import sqlite3
import time
from collections import Counter
from pathlib import Path

from home import comes, until
from journeys import journey

WORK = {"Fix the upload": [["work", 2], ["say", "The retry starts too early."], ["did", "read", "src/upload.rs"], ["work", 1], ["limit", "five", 7200]]}


def begin(home, *more, model="opus"):
    """Rex, Vapor, and a session that will reach its limit, open in front of the person."""
    home.begin()
    for command in more:
        home.vapor(*command)
    home.plan(**WORK)
    me = home.screen()
    home.start_session("Fix the upload", model)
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


def drawn_as_recorded(home):
    """The screen that takes the whole terminal draws the second question about the copy by moving rows. Vapor lost it that way once, and
    a journey in which everything is written again would prove nothing."""
    told, whole = home.calls("terminal"), [r for r in home.calls("screen") if r["whole"]]
    home.say("Rex told where its cursor is:", told[-1]["columns"] if told else None, "it knows frames:", told and told[-1]["framed"])
    home.check(not whole or home.calls("moves rows"), "no client moved a row, so nothing is proven about its second question")


@journey("limit.switch", "limit.safe", limit=150)
def other_login(home):
    home.login("claude")
    ben = home.login("claude", "ben@example.com", ".claude-ben")
    me, first = begin(home, ("harness", "add", "--provider", "claude", "--config-dir", str(ben), "--email", "ben@example.com"))
    new = moved(home, first, "claude")
    home.check(new["account"] != first["account"], "it has the same login as before")
    home.front("Copied to ben@example.com", "Done.", picture="continued")  # Vapor's own line stands on the screen behind Claude's.
    me.sees("1 done")
    me.picture("after")
    with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as db:
        def answered():
            return db.execute(
                "SELECT action, outcome, person_typed FROM session_limit_history "
                "WHERE first_answer_at_secs IS NOT NULL AND account_id = ? AND next_account_id = ?",
                (first["account"], new["account"]),
            ).fetchall()

        rows = until(answered, "the new login answered but its limit is still open")
        home.check(rows == [("moved", "went_on", 0)], f"unexpected limit history: {rows}")


@journey("limit.other-client", "limit.safe", limit=150)
def other_client(home):
    home.login("claude")
    home.login("codex")
    me, first = begin(home)
    moved(home, first, "codex")
    home.front("Continued", picture="continued")
    line = next(line for line in home.app.text().splitlines() if "Continued" in line)
    home.check("Codex" in line, f"the line in the pane doesn't name the new client: {line}")
    me.sees("Codex")
    me.picture("after")


def with_a_label(home, client, model):
    """The first text for the next client is so long that its editor shows only a label. How long that text is depends on the names of folders,
    so here the clients fold it from 500 letters on. The real ones do it from 800 (Claude Code) and 1,000 (Codex)."""
    home.login("claude")
    home.login("codex")
    home.set("folds", 500)
    me, first = begin(home, model=model)
    new = moved(home, first, client)
    home.front("Done.", picture="continued")
    home.check([r["pid"] for r in home.calls("label")] == [new["pid"]], f"no client drew a label, so nothing is proven: {home.calls('label')}")
    me.sees("1 done")


@journey("limit.other-client", limit=150)
def label_in_codex(home):
    with_a_label(home, "codex", "opus")


@journey("limit.other-client", limit=150)
def label_in_claude(home):
    with_a_label(home, "claude", "sol")


def nobody_has_room(home, client, model):
    """The only login is used up. The session waits, says so, and goes on after the reset."""
    login = home.login(client, five=96, five_resets=45 / 3600)
    reset = json.loads((login / "trial.json").read_text())["five_resets"]
    home.begin()
    home.plan(**{"Fix the upload": [["work", 1], ["say", "The retry starts too early."], ["limit"], ["work", 3], ["say", "It waits for the lock."]]})
    me = home.screen()
    home.start_session("Fix the upload", model)
    first = home.client("Fix the upload")
    until(lambda: home.client(first["pid"])["state"] == "limit", "it reaches no limit")
    me.sees("Fix the upload", "limit")
    me.picture("waits")
    home.check("harness" not in me.text(), "the screen says “harness” where the prompt says “login”")
    me.tap("Fix the upload")
    home.front("automatically at" if client == "claude" else "try again at", picture="waits")
    said = until(lambda: [r for r in home.calls("step") if r["step"] == "say"][1:], "it doesn't go on after the reset", 150)
    home.check(said[0]["at"] >= reset, f"it went on {reset - said[0]['at']:.0f} s before the reset")
    home.say(f"it went on {said[0]['at'] - reset:.0f} s after the reset")
    me.sees("1 done")
    me.picture("after")
    home.check(not comes(lambda: len(home.calls("prompt")) > 2, 6), "it was told to go on more than once")


def claudes(home, *names, trusts=None, more={}, **first):
    """Several logins of Claude Code. The person added all but the first one to Vapor by hand, and trusted folders only there."""
    home.login("claude", trusts=trusts, **first)
    folders = [home.login("claude", f"{name}@example.com", f".claude-{name}", trusts=trusts and [], **more) for name in names]
    home.begin()
    for name, folder in zip(names, folders):
        home.vapor("harness", "add", "--provider", "claude", "--config-dir", str(folder), "--email", f"{name}@example.com")


def recorded(home):
    """Which conversation Vapor has for each session."""
    with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as db:
        rows = [json.loads(facets) for facets, in db.execute("SELECT facets_json FROM core_tasks")]
    return {row["vapor.native_session"]["id"] for row in rows if "vapor.native_session" in row}


@journey("limit.switch", "limit.safe", limit=200, classic=True)
def four_panes(home):
    """Four sessions reach the week's limit of their login together, which showed 7% before. Two have helpers that are refused one after
    the other, and two a shell that runs on. Nobody touches a key, and each session goes on once, in a copy of its own conversation."""
    claudes(home, "ben", week=7, week_resets=108, out_of_credits=True)
    parts = [[f"Check part {n}", 8 + 3 * n] for n in range(1, 7)]
    ends = [["say", "It is done."]]
    home.plan(**{"Sort the photos": [["work", 2], ["helpers", parts, "sleep 600"], ["work", 900]],
                 "Name the parts": [["work", 2], ["helpers", parts[:3]], ["work", 900]],
                 "Test the door": [["work", 2], ["helpers", [], "sleep 600"], ["work", 900]],
                 "Fix the upload": [["work", 900]], "ontinu": [["work", 3], *ends]})
    names = ["Sort the photos", "Name the parts", "Test the door", "Fix the upload"]
    me = home.screen()
    for name in names:
        home.start_session(name, "opus", "max")
    until(lambda: len(home.calls("prompt")) == 4 and len([r for r in home.calls("step") if r["step"] == "helpers"]) == 3, "not all four are at work")
    time.sleep(3)
    old = {c["session"]: c for c in home.clients()}
    for name in names:
        home.tell(name, "steps", steps=[["limit", "week", 108 * 3600]])
    since = time.time()
    me.tap("Sort the photos")
    home.front("hit your weekly limit", picture="menu")

    def all_told():
        """Four texts, and four clients on the other login."""
        there = home.clients()
        return there if len(home.calls("prompt")) >= 8 and [c["login"] for c in there] == ["ben@example.com"] * 4 else None
    new = until(all_told, lambda: f"not all four go on by themselves: {[(c['login'], c['state'], c['first']) for c in home.clients()]}", 100)
    new = {c["session"]: c for c in new}
    home.say("they went on after", *(f"{r['at'] - since:.0f} s" for r in home.calls("prompt")[4:]))
    home.check(new.keys() == old.keys(), "a session was lost, or a new one came")
    copied = {r["pid"]: r["old"] for r in home.calls("copied")}
    for session, c in new.items():
        home.check(copied.get(c["pid"]) == old[session]["id"], f"“{old[session]['first']}” goes on with another conversation")
    drawn_as_recorded(home)
    until(lambda: recorded(home) == {c["id"] for c in new.values()}, lambda: "Vapor has the old conversations on record", 20)
    me.sees("4 done", within=40)
    me.picture("after")
    home.front("It is done.", picture="continued")
    home.check(not comes(lambda: len(home.calls("prompt")) != 8, 6), f"{len(home.calls('prompt')) - 4} texts for four sessions")


@journey("limit.other-client", "limit.switch", "limit.safe", limit=300)
def five_to_codex(home):
    """Every login of Claude is used up, three of Codex have little room, a fourth has much but only a smaller model, and Antigravity has much
    and the earliest reset. Five sessions reach the limit together. Nobody touches a key, and each goes on in Codex once, with what it did and
    a model as strong, spread over the logins. Then one of these is used up, and its sessions go on with another. Antigravity gets them only
    when none is left."""
    home.login("codex", week=93, week_resets=60)
    home.login("agy", five=4, week=6, week_resets=50)
    claudes(home, "ben", "cem", week=95, week_resets=108, more={"week": 100, "week_resets": 107})
    for name, more in (("dan", {"week": 88}), ("eva", {"week": 90}), ("gus", {"week": 10, "offers": ["gpt-6.2-sol", "gpt-6.2-terra"]})):
        folder = home.login("codex", f"{name}@example.com", f".codex-{name}", week_resets=60, **more)
        home.vapor("harness", "add", "--provider", "codex", "--config-dir", str(folder), "--email", f"{name}@example.com")

    def known():
        """Vapor has read what each login has used and which models it offers, as it has after the first minute."""
        file, rows = home.root / ".cache/vapor/models.json", json.loads(home.ask("/v1/snapshot"))["accounts"]
        lists = json.loads(file.read_text()) if file.exists() else {}
        return len(rows) == 8 and all((row.get("usage") or {}).get("observed_at_secs") and (row["provider"] != "codex" or lists.get(row["id"], {}).get("read")) for row in rows)
    until(known, "Vapor doesn't read every login", 100)
    names = ["Sort the photos", "Name the parts", "Test the door", "Fix the upload", "Draw the map"]
    helps = {names[0]: [["helpers", [["Check part 1", 11], ["Check part 2", 14]], "sleep 600"]], names[1]: [["helpers", [], "sleep 600"]]}
    home.plan(**{"handoff bundle": [["work", 900]], "ontinu": [["work", 900]],
                 **{name: [["work", 1], ["say", f"{name}: the first half is done."], *helps.get(name, []), ["work", 900]] for name in names}})
    me = home.screen()
    for name in names:
        home.start_session(name, "opus", "max")
    until(lambda: len([r for r in home.calls("step") if r["step"] == "say"]) == 5, "not all five are at work")
    time.sleep(3)
    old = {c["session"]: c for c in home.clients()}
    for name in names:
        home.tell(name, "steps", steps=[["limit", "week", 108 * 3600]])

    def all_in(client, *without):
        """The five sessions, when each has this client, on a login with room, and it has heard what to do."""
        since = time.time()

        def there():
            told, now = {r["pid"] for r in home.calls("prompt")}, home.clients()
            ready = [c for c in now if c["client"] == client and c["login"] not in without and c["pid"] in told]
            return {c["session"]: c for c in now} if len(now) == len(ready) == 5 else None
        found = until(there, lambda: f"not all five go on in {client}: {[(c['client'], c['login'], c['state'], (c['first'] or '')[:20]) for c in home.clients()]}", 80)
        home.say("they went on after", *(f"{r['at'] - since:.0f} s" for r in home.calls("prompt") if r["at"] > since), "with", *(c["login"] for c in found.values()))
        home.check(found.keys() == old.keys(), "a session was lost, or a new one came")
        return found

    def with_their_work(clients):
        for session, c in clients.items():
            name = old[session]["first"]
            prompt = next(r["prompt"] for r in home.calls("prompt") if r["pid"] == c["pid"])
            given = Path(re.search(r"/[^\s\"']+/handoffs/[\w-]+\.json", prompt)[0]).read_text()
            home.check(f"{name}: the first half is done." in given, f"“{name}” goes on in {c['client']} without its work")
            home.check(not any(f"{other}: the" in given for other in names if other != name), f"“{name}” has the work of another session")
    new = all_in("codex")
    with_their_work(new)
    spread = Counter(c["login"] for c in new.values())
    home.check(sorted(spread.values()) == [1, 2, 2], f"three logins have little room, and the five sessions are on {dict(spread)}")
    for c in new.values():
        home.check("astra" in c["model"] and 'effort="max"' in " ".join(c["args"]), f"a session is weaker: {c['model']} {c['args'][-6:]}")
    me.sees("5 working")
    me.picture("in-codex")
    me.tap(names[0])
    home.front("Continued in Codex", picture="continued")
    home.check(not comes(lambda: len(home.calls("prompt")) != 10, 6), f"{len(home.calls('prompt')) - 5} texts for five sessions")

    full = spread.most_common(1)[0][0]
    gone = {session: c for session, c in new.items() if c["login"] == full}
    for c in gone.values():
        home.tell(c["pid"], "steps", steps=[["limit", "week", 60 * 3600]])
    last = all_in("codex", full)
    for session, c in new.items():
        home.check(last[session]["id"] == c["id"], f"“{old[session]['first']}” goes on with another conversation")
        home.check(session in gone or last[session]["pid"] == c["pid"], f"“{old[session]['first']}” moved, although its login has room")
    home.check(not comes(lambda: len(home.calls("prompt")) != 10 + len(gone), 6), f"{len(home.calls('prompt')) - 10} texts for {len(gone)} sessions")

    since = time.time()
    for c in last.values():
        home.tell(c["pid"], "steps", steps=[["limit", "week", 60 * 3600]])
    end = all_in("agy")
    with_their_work(end)
    for c in end.values():
        home.tell(c["pid"], "steps", steps=[["say", "It is done."], ["wait"]])
    me.sees("5 done", within=60)
    me.picture("after")
    # The last two are full in the same moment. A session may still try the other one, which nobody knew to be full.
    tried = sum(r["at"] > since and r["client"] == "codex" for r in home.calls("prompt"))
    home.check(tried <= 5, f"the five sessions tried full logins {tried} times")
    home.check(not comes(lambda: len(home.calls("prompt")) != 15 + len(gone) + tried, 6), f"{len(home.calls('prompt')) - 10 - len(gone)} texts for five sessions")


@journey("limit.switch", "limit.safe", "sessions.reopen", limit=200, classic=True)
def copied_twice(home):
    """Claude goes on in a copy with a new ID on every other login. After two moves nothing is missing. The closed session comes back
    with the newest copy, from the list and by the ID that the conversation began with. Two logins belong to an organization with a name."""
    claudes(home, "ben", "cem", week_resets=60, more={"organization": "Example & Sons"})
    home.plan(**{"Fix the upload": [["work", 1], ["say", "Step 1 is done."], ["work", 1], ["limit", "week", 60 * 3600]],
                 "ontinu": [["work", 4], ["say", "Step 2 is done."], ["work", 1], ["limit", "week", 90 * 3600]]})
    me = home.screen()
    home.start_session("Fix the upload", "opus", "max")
    first = home.client("Fix the upload")
    second = moved(home, first, "claude")
    until(lambda: home.calls("prompt")[1:], "nobody tells it to go on")
    second = home.client(second["pid"])  # Its new ID comes with the copy.
    home.plan(ontinu=[["work", 2], ["say", "Step 3 is done."]])
    last = moved(home, second, "claude")
    until(lambda: home.calls("prompt")[2:], "nobody tells the third one to go on")
    last = home.client(last["pid"])

    def words():
        """What the newest copy has of the work, in its order."""
        text = next(home.root.glob(f".claude*/projects/*/{last['id']}.jsonl")).read_text()
        return re.findall(r'"text": "(Step \d is done\.)"', text)
    until(lambda: words()[2:], lambda: f"the newest copy has {words()}", 40)  # The list says "1 done" for a moment in every switch.
    me.sees("1 done")
    home.check(second["id"] in last["args"], f"the third login was started with {last['args']}, and the second one's conversation is {second['id']}")
    home.check(len({c["login"] for c in (first, second, last)}) == 3, "it came back to a login that is used up")
    home.check(len({c["id"] for c in (first, second, last)}) == 3, "Claude made no copy")
    home.check(len(home.calls("prompt")) == 3, f"{len(home.calls('prompt')) - 1} texts for two moves")
    drawn_as_recorded(home)
    home.check(words() == [f"Step {n} is done." for n in (1, 2, 3)], f"the newest copy has {words()}")
    until(lambda: recorded(home) == {last["id"]}, "Vapor has an older conversation on record", 20)
    home.check("(Branch)" not in me.text(), "the list shows Claude's name for the copy")
    me.tap("Fix the upload")
    home.front("Step 3 is done.", "(Branch)", picture="copied")
    home.app.type("/exit")
    home.app.key("enter")
    me.sees("1 closed")
    me.tap("1 closed")
    me.sees("closed · all", "Fix the upload")
    me.tap("Fix the upload")
    again = until(lambda: next((c for c in home.clients() if c["pid"] != last["pid"]), None), "it doesn't come back")
    home.check((again["id"], again["login"]) == (last["id"], last["login"]), f"it comes back with {again['id']} on {again['login']}, and {last['id']} is the newest")
    home.front("Step 3 is done.", picture="again")
    home.app.type("/exit")
    home.app.key("enter")
    until(lambda: all(task["state"] == "exited" for task in json.loads(home.ask("/v1/tasks"))), "the session doesn't end")
    home.app.open("by-id", ["vapor", "sessions", "resume", first["id"]], home.root / "work")
    by_id = until(lambda: next(iter(home.clients()), None), lambda: f"the first ID opens nothing: {home.app.text()[-300:]}", 30)
    home.check(by_id["id"] == last["id"], f"the first ID opens {by_id['id']}, and {last['id']} is the newest")


@journey("limit.switch", "limit.safe", "sessions.reopen", limit=150, classic=True, new=True)
def refused_at_once(home):
    """The login is full when the person asks for more. The session goes on in a copy, and the ID that the conversation began with opens that
    one, although Claude's classic screen shows the refusal before the request and the refusal are in the file of the original."""
    claudes(home, "ben", week_resets=60)
    home.plan(**{"Fix the upload": [["work", 1], ["say", "The upload works."]], **{words: [["work", 1], ["say", "The tests are there."]] for words in ("Write the tests", "ontinu")}})
    me = home.screen()
    home.start_session("Fix the upload", "opus", "max")
    first = home.client("Fix the upload")
    me.tap("Fix the upload")
    home.front("The upload works.")
    home.meter(".claude", week=100, week_resets=60)
    home.app.type("Write the tests")
    home.app.key("enter")
    last = moved(home, first, "claude")
    home.front("The tests are there.", picture="continued")
    last = home.client(last["pid"])
    home.say("the texts:", [call["prompt"][:200] for call in home.calls("prompt")])
    home.check(last["id"] != first["id"], "Claude made no copy")
    until(lambda: recorded(home) == {last["id"]}, "Vapor has the original on record", 20)
    home.app.type("/exit")
    home.app.key("enter")
    until(lambda: all(task["state"] == "exited" for task in json.loads(home.ask("/v1/tasks"))), "the session doesn't end")
    home.app.open("by-id", ["vapor", "sessions", "resume", first["id"]], home.root / "work")
    by_id = until(lambda: next(iter(home.clients()), None), lambda: f"the first ID opens nothing: {home.app.text()[-300:]}", 30)
    home.check(by_id["id"] == last["id"], f"the first ID opens {by_id['id']}, and {last['id']} is the newest")


def redrawn(home):
    """Why Vapor had clients draw their screens again, the control that it didn't know, and whether it could read them after that."""
    with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as db:
        rows = db.execute("SELECT data FROM events WHERE type = 'session.screen.redrawn' ORDER BY seq").fetchall()
    return [(row["why"], row["control"], row["helped"]) for row in (json.loads(data) for data, in rows)]


@journey("limit.switch", "limit.safe", "sessions.reopen", limit=240)
def lost_question(home):
    """Claude draws its second question about the copy with a control that Vapor's model of the screen doesn't know. From then on Vapor's
    picture is wrong, while Claude says that a dialog is open. Vapor has it draw its screen again, once, and reads the question. That
    happens out of sight at a limit, and in the pane of a person, who sees the same screen before and after."""
    claudes(home, "ben", "cem", week_resets=60)
    home.set("up", "k")
    home.plan(**{"Fix the upload": [["work", 1], ["say", "Step 1 is done."], ["work", 1], ["limit", "week", 60 * 3600]],
                 "ontinu": [["work", 2], ["say", "Step 2 is done."]]})
    me = home.screen()
    home.start_session("Fix the upload", "opus")
    second = moved(home, home.client("Fix the upload"), "claude")
    until(lambda: home.calls("prompt")[1:], "nobody tells it to go on")
    until(lambda: redrawn(home) == [("dialog", "CSI k", True)], lambda: f"redraws at the limit: {redrawn(home)}")
    me.sees("1 done", within=40)

    # The person closes it, and its login is used up when they open it again. So it opens with another one, and the person answers.
    home.approvals("off")
    me.tap("Fix the upload")
    home.front("Step 2 is done.")
    home.app.type("/exit")
    home.app.key("enter")
    me.sees("1 closed")
    home.meter(f".claude-{second['login'].split('@')[0]}", week=100, week_resets=90)
    home.act(do="login", id=second["account"], act="read_again")
    me.tap("1 closed")
    me.sees("closed · all", "Fix the upload")

    def opens():
        me.tap("Fix the upload")
        return comes(home.clients, 4)
    last = until(opens, "no client opens the session again", 20)[0]  # A card can move the list right under a tap.
    home.front("This session belongs to another account")
    home.check(last["login"] != second["login"], "it opens with the login that is used up")
    home.say("it opens with", last["login"])
    for key in ("down", "down", "enter"):
        home.app.key(key)
    home.front("Copy this session to", "Continue", "Go Back", picture="before")
    before = home.app.text()
    until(lambda: redrawn(home) == [("dialog", "CSI k", True)] * 2, lambda: f"redraws in the pane: {redrawn(home)}")
    home.picture("after", home.app.text())
    home.check(home.app.text() == before, "the person sees another screen after the redraw")
    home.check([r["up"] for r in home.calls("moves rows")] == ["k", "k"], "a second question was drawn without the unknown control")
    home.app.key("up")
    home.app.key("enter")
    home.front("Step 2 is done.", f"Copied to {last['login']}", picture="copied")
    keys = [r["key"] for r in home.calls("key") if r["pid"] == last["pid"]]
    home.check(keys == ["down", "down", "enter", "up", "enter"], f"the client got {keys}")


@journey("limit.switch", limit=200, classic=True)
def worktree(home):
    """One session works in a worktree, and one in a folder inside another repository. The other login has never seen them, so Claude
    asks whether to trust each repository. The person has said yes on the first login, so nobody is asked again."""
    for repository, commands in {"work": ["worktree add ../upload"], "site": []}.items():
        (home.root / repository / "pages").mkdir(parents=True, exist_ok=True)
        for command in ("init", "commit --allow-empty --message Start", *commands):
            done = home.run("git", "-c", "user.name=Ana", "-c", "user.email=ana@example.com", *command.split(), folder=home.root / repository)
            home.check(done.returncode == 0, f"git {command}: {done.stderr}")
    claudes(home, "ben", trusts=["work", "site"], week_resets=60)
    names = {"Fix the upload": "upload", "Name the page": "site/pages"}
    home.plan(**{name: [["work", 4], ["limit", "week", 60 * 3600]] for name in names})
    me = home.screen()
    for name, folder in names.items():
        home.start_session(name, "opus", "max", folder)
    until(lambda: len(home.calls("prompt")) == 2, "the sessions don't start")
    home.check(not home.calls("chose"), "Claude asks about a repository that this login trusts")
    goes_on = comes(lambda: len(home.calls("prompt")) == 4, 60)
    me.picture("after")
    home.check(goes_on, f"not both go on: {[(c['login'], c['state'], str(c['said'])[-90:]) for c in home.clients()]}")
    if goes_on:
        yes = [r for r in home.calls("chose") if r["choice"] == "Yes, I trust this repository"]
        home.check(len(yes) == 2, f"{len(yes)} of 2 say yes to the repository")
        me.sees("2 done")


@journey("limit.wait", limit=240)
def claude_waits(home):
    nobody_has_room(home, "claude", "opus")


@journey("limit.wait", limit=240)
def codex_waits(home):
    nobody_has_room(home, "codex", "sol")


@journey("limit.safe", limit=150)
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
    until(lambda: home.client(first["pid"])["typed"], "the draft doesn't arrive in the session", 20)
    home.check(home.client(first["pid"])["typed"] == "and look at", "the draft isn't whole")
    home.front("and look at", picture="draft")
    until(lambda: len(home.clients()) == 1, "the replacement still runs")


@journey("limit.wait", "missions.wait", "usage.line", limit=150)
def no_login(home):
    """Every login is used up for hours. One item says until when, and the session names the first reset of them all."""
    home.login("claude")
    home.login("codex", five=100, five_resets=4)
    home.begin()
    home.plan(**{"Fix the upload": [["work", 1], ["say", "The retry starts too early."], ["limit", "five", 5 * 3600 - 600]]})
    me = home.screen()
    home.start_session("Fix the upload", "opus")
    me.sees("No usage left")
    # Vapor reads the numbers of a login every three minutes, and the item comes with them.
    home.act(do="login", id="claude:ana-example", act="read_again")
    me.sees("No login has room until")
    me.picture("empty")
    text = me.text()
    first_reset = re.search(r"No login has room until (\S+)", text)[1]
    # A narrow row says `6:42p`.
    codex = re.split("Codex ana|Cdx ana", text, maxsplit=1)[1][:80]
    home.check(first_reset.rstrip("m") in codex, f"the item says {first_reset}, and the row of Codex another time: {codex}")
    row = text.rsplit("Fix the upload", 1)[1][:160]
    home.check(first_reset in row, f"the session doesn't name the first reset, {first_reset}: {row}")
    me.tap("Fix the upload")
    shown = home.front("automatically at", picture="pane")
    home.check("mission reserve" not in shown, "the pane offers the reserve for missions, and there is none")
    home.check("harness" not in shown, "the pane says “harness” where the screen says “login”")


@journey("limit.wait", "limit.claim", "usage.forecast", limit=270)
def free_reset(home):
    """The week of the only login is used up, and Claude has a free reset for it. Vapor claims it once, and the session goes on by itself."""
    home.free_reset(home.login("claude", week=60, week_resets=60))
    home.begin()
    home.stop("vapord")
    home.start_daemon()  # It looks at every login that it knows when it starts, and then every three minutes.
    until(lambda: any("usage" in r["url"] for r in home.calls("page opened")), "Vapor doesn't look for free resets", 60)
    home.plan(**{"Fix the upload": [["work", 1], ["say", "The retry starts too early."], ["limit", "week"], ["work", 1], ["say", "It waits for the lock."]]})
    me = home.screen()
    home.start_session("Fix the upload", "opus")
    claimed = until(lambda: home.calls("reset claimed"), "it doesn't claim the reset", 60)[0]["at"]
    me.picture("claimed")
    said = until(lambda: [r for r in home.calls("step") if r["step"] == "say"][1:], "the session doesn't go on after the claimed reset", 200)[0]["at"]
    home.check(said - claimed < 45, f"the session goes on {said - claimed:.0f} s after the claimed reset, with the next reading of every login")
    me.sees("1 done", "100%", within=60)
    me.misses("No login has room", "free reset")
    me.picture("after")
    home.check(len(home.calls("reset claimed")) == 1 and len(home.calls("prompt")) == 2, "it claimed or went on more than once")


@journey("limit.claim", limit=240)
def codex_free_reset(home):
    """The week of the session's login is used up, days before it ends. Vapor claims its free reset, once, and the session goes on where it is,
    although another login of Codex has room. A third one is used up, too. Its week ends within a day, so its free reset stays."""
    free = int(time.time()) + 8 * 86400
    home.login("codex", week=60, week_resets=84, free=free)
    home.begin()
    for name, more in (("ben", {"week": 100, "week_resets": 20, "free": free}), ("cem", {"week": 20, "week_resets": 108})):
        folder = home.login("codex", f"{name}@example.com", f".codex-{name}", **more)
        home.vapor("harness", "add", "--provider", "codex", "--config-dir", str(folder), "--email", f"{name}@example.com")

    def known():
        rows = json.loads(home.ask("/v1/snapshot"))["accounts"]
        return len(rows) == 3 and all((row.get("usage") or {}).get("observed_at_secs") for row in rows)
    until(known, "Vapor doesn't read every login", 100)
    home.plan(**{"Fix the upload": [["work", 2], ["say", "The retry starts too early."], ["limit", "week"]], "ontinu": [["work", 1], ["say", "It waits for the lock."]]})
    me = home.screen()
    home.start_session("Fix the upload", "astra", "max")
    first = home.client("Fix the upload")
    home.check(first["login"] == "ana@example.com", f"it starts on {first['login']}, and the week of ana@example.com ends first")
    refused = until(lambda: [r for r in home.calls("step") if r["step"] == "limit"], "it reaches no limit")[0]["at"]
    until(lambda: home.calls("reset claimed"), "Vapor doesn't claim the reset", 60)
    me.tap("Fix the upload")
    said = until(lambda: [r for r in home.calls("step") if r["step"] == "say"][1:], "the session doesn't go on after the claimed reset", 60)[0]["at"]
    home.say(f"it went on after {said - refused:.0f} s")
    home.front("It waits for the lock.", picture="goes-on")
    me.sees("1 done", within=60)
    me.misses("No login has room")
    me.picture("after")
    home.check([c["pid"] for c in home.clients()] == [first["pid"]], "the session moved, although its login has a new week")
    home.check(not comes(lambda: len(home.calls("prompt")) != 2 or len(home.calls("reset claimed")) != 1, 6), "it claimed or went on more than once")
    home.check(home.calls("reset claimed")[0]["login"] == "ana@example.com", "it claimed the reset of another login")


def reset_elsewhere(home, client, model, login, key, hours, **claimed):
    """The person claims a reset at the maker, and Vapor sees it in its next reading. The session that waited goes on, hours before the old reset."""
    home.login(client, **{key: 90, key + "_resets": hours})
    home.begin()
    home.plan(**{"Fix the upload": [["work", 1], ["limit", key]]})
    me = home.screen()
    me.sees("10%", within=60)
    home.start_session("Fix the upload", model)
    me.sees("No usage left")
    home.act(do="login", id=login, act="read_again")
    me.sees("No login has room until")
    if client == "agy":  # The person puts a login on hold that is used up, so Vapor asks before it uses it again.
        home.act(do="login", id=login, act={"hold": {"until": None}})
        me.sees("on hold")
    time.sleep(2)  # Vapor counts in whole seconds, and a person needs more than one to claim a reset.
    home.meter(client, **claimed)
    home.act(do="login", id=login, act="read_again")
    if client == "agy":
        me.size(90, 60)  # Beside a preview, the row of a request that waits its turn has no room for all of this.
        me.sees("Antigravity (local)", "has room again. Take it off hold?")
        me.picture("room-again")
        me.tap("Take it off hold?")  # The item opens, with its first answer highlighted.
        me.key("enter")
    since = time.time()
    until(lambda: home.calls("prompt")[1:], "the session doesn't go on after the reset", 60)
    home.say(f"it went on after {time.time() - since:.0f} s")
    me.sees("1 done")
    me.misses("No login has room", "limit")
    me.picture("after")
    home.check(len(home.calls("prompt")) == 2, "it was told to go on more than once")


@journey("limit.wait", limit=150)
def claude_reset_elsewhere(home):
    reset_elsewhere(home, "claude", "opus", "claude:ana-example", "week", 60, week=0)  # Claude's week keeps its end.


@journey("limit.wait", limit=150)
def codex_reset_elsewhere(home):
    reset_elsewhere(home, "codex", "sol", "codex:ana-example", "five", 4, five=8, five_resets=5)


@journey("limit.wait", "usage.actions", limit=150)
def held_login(home):
    reset_elsewhere(home, "agy", "neon", "agy:local", "five", 4, five=8, five_resets=5)
