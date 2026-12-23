# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Days with several usage limits. Nobody touches a session after its first prompt, and every one of them finishes."""
import json
import re
import sqlite3
import threading
import time
from pathlib import Path

from home import choice, comes, until
from journeys import journey
from journeys.limits import moved
from journeys.update import second_login
from update import Person

GOES_ON = "ontinu"  # It is in every text with which Vapor carries a turn on, and in no first prompt.


def second_claude(home, **more):
    ben = home.login("claude", "ben@example.com", ".claude-ben", **more)
    return "harness", "add", "--provider", "claude", "--config-dir", str(ben), "--email", "ben@example.com"


def third_claude(home):
    """A login whose five hours are used up when the day begins, and when they end: after 185 to 245 seconds. The service reads each login
    180 seconds after its start, and the next time at 360. So a session only goes on there in time if it reads once more after the reset. No
    session starts there, because one whose own login is back within ten minutes stays and waits."""
    carl = home.login("claude", "carl@example.com", ".claude-carl", week_resets=72, five=100, five_resets=185 / 3600)
    end = json.loads((carl / "trial.json").read_text())["five_resets"]
    return ("harness", "add", "--provider", "claude", "--config-dir", str(carl), "--email", "carl@example.com"), end


def turn(step, *seconds):
    """What one login gets done: a step, and then its five hours are used up for these seconds."""
    return [["work", 5], ["say", f"Step {step} is done."], *(["limit", "five", s] for s in seconds)]


@journey("limit.switch", "limit.other-client", "limit.wait", "limit.safe", limit=420)
def one_session(home):
    """Two logins of Claude Code, then Codex, a wait until a third login of Claude Code has room again, and back to Claude Code there."""
    home.login("claude", week_resets=24, five_resets=2)
    add = second_claude(home, week_resets=48)
    third, back = third_claude(home)
    home.login("codex", week_resets=72)
    home.begin()
    home.vapor(*add)
    home.vapor(*third)
    home.plan(**{"Fix the upload": [*turn(1), ["work", 900]], GOES_ON: turn(2, 7200)})
    me = home.screen()
    home.start_session("Fix the upload", "opus", "max")
    first = here = home.client("Fix the upload")
    ran = [strength(first)]
    me.tap("Fix the upload")
    home.front("Fix the upload")

    def goes_on(step, client, login, says, *seconds, within=60):
        """The next process takes the session over, says so in the pane, and gets one text. Claude Code takes the whole terminal, so Vapor's
        own lines stand on the screen behind it."""
        nonlocal here
        here = moved(home, here, client, within)
        home.check(here["login"] == login, f"step {step} is on {here['login']}")
        home.check((here["session"], here["task"]) == (first["session"], first["task"]), f"step {step} belongs to another session")
        home.front(says, picture=f"step-{step}")
        lines = [line for line in home.app.text().splitlines() if line.startswith("── Continued")]
        home.check(client == "claude" or len(lines) == step - 1 and says in lines[-1], f"after the move to step {step} the pane says: {lines}")
        ran.append(strength(here))
        until(lambda: len(home.calls("prompt")) >= step, f"nobody tells it to go on with step {step}", 45)
        home.plan(**{GOES_ON: turn(step + 1, *seconds)})
        home.check(len(home.calls("prompt")) == step, f"Vapor typed more than one text before step {step}")

    until(lambda: any(r["step"] == "say" for r in home.calls("step")), "step 1 isn't done")
    home.tell("Fix the upload", "steps", steps=[["limit", "five", 7200]])
    goes_on(2, "claude", "ben@example.com", "Copied to ben@example.com", 7200)
    goes_on(3, "codex", "ana@example.com", "Continued in Codex, ana@example.com")
    until(lambda: here["pid"] in [c["pid"] for c in home.clients() if c["state"] == "limit"], "Codex reaches no limit", 30)
    home.front("No login has room", picture="waits")
    me.sees("Fix the upload", "limit")
    me.picture("waits")
    goes_on(4, "claude", "carl@example.com", "You are continuing", within=300)
    late = home.calls("prompt")[3]["at"] - back
    home.say(f"it went on {late:.0f} s after the reset")
    home.check(0 <= late < 45, f"it went on {late:.0f} s after the reset")
    me.sees("1 done", within=40)
    me.picture("after")
    home.check(not comes(lambda: len(home.calls("prompt")) > 4, 8), "Vapor typed something after the last answer")
    home.vapor("msg", "send", first["session"], "Look at the log, too", "--mode", "main")
    until(lambda: "Look at the log, too" in home.calls("prompt")[-1]["prompt"], "a message for the session doesn't arrive", 45)
    time.sleep(3)
    home.check(len(home.calls("prompt")) == 5, "the message arrived more than once")
    home.say("the models and levels, step by step:", ran)
    home.check([r[:2] for r in ran] == [("opus", "max"), ("opus", "max"), ("astra", "max"), ("opus", "max")], f"the session got weaker on the way: {ran}")


@journey("limit.switch", "limit.wait", "limit.safe", limit=420)
def four_sessions(home):
    """Four sessions share a login when it is used up, and each goes on once with the next one. That one is used up, too, so they
    wait together. After a third login's reset each goes on once more."""
    home.login("claude", week_resets=24, five_resets=2)
    add = second_claude(home, week_resets=48)
    third, _ = third_claude(home)
    home.begin()
    home.vapor(*add)
    home.vapor(*third)
    names = ["Fix the upload", "Sort the photos", "Write the letter", "Test the door"]
    home.plan(**{name: [["work", 900]] for name in names}, **{GOES_ON: [["work", 900]]})
    me = home.screen()
    for name in names:
        home.start_session(name, "opus", "max")

    def all_on(login):
        """All four, once each has a process on this login that was told what to do, and no other is left."""
        there = [c for c in home.clients() if c["login"] == login and c["state"] == "work"]
        return there if len(there) == len(home.clients()) == 4 else None

    here = until(lambda: all_on("ana@example.com"), "not all four work on the first login", 60)
    sessions = {c["session"] for c in here}
    for login, within in (("ben@example.com", 90), ("carl@example.com", 320)):
        before = len(home.calls("prompt"))
        for c in here:
            home.tell(c["session"], "steps", steps=[["say", "Half of it is done."], ["limit", "five", 7200]])
        here = until(lambda: all_on(login), lambda: f"not all four go on with {login}: {[(c['login'], c['state']) for c in home.clients()]}", within)
        me.picture(login.split("@")[0])
        home.check({c["session"] for c in here} == sessions, "a session was lost, or a new one came")
        told = [r["pid"] for r in home.calls("prompt")[before:]]
        home.check(sorted(told) == sorted(c["pid"] for c in here), f"{len(told)} texts for four sessions")
    home.check(not comes(lambda: len(home.calls("prompt")) > 12, 6), "a session was told to go on more than once")


def watch(home, done):
    """Only on this branch: says each change of what the service knows about the logins of Codex, its leases, and the sessions."""
    seen, short = {}, lambda login: str(login or "").replace("-example", "")
    while not done.is_set():
        try:
            pool, now = json.loads(home.ask("/v1/snapshot")), {}
            for row in pool["accounts"]:
                if row["provider"] == "codex":
                    usage = row.get("usage") or {}
                    now["login " + short(row["id"])] = {"used": (usage.get("weekly") or {}).get("used"), "read": usage.get("observed_at_secs"),
                                                          "ready": row["readiness"], "notes": row.get("facets", {}).get("vapor.at_limit")}
            for lease in pool["leases"]:
                now[f"lease {lease['session_id'][-4:]}"] = {"on": short(lease["account_id"]), "since": lease["acquired_at_secs"], "token": lease["token"]}
            with sqlite3.connect(home.root / ".local/share/vapor/vapor.db", timeout=1) as store:
                for (record,) in store.execute("SELECT record_json FROM core_tasks"):
                    task = json.loads(record)
                    now[f"session {task['title'][:4]}"] = {"id": (task.get("session_id") or "")[-4:], "state": task["state"], "on": short(task.get("account_id"))}
            for key in sorted(now.keys() | seen.keys()):
                if now.get(key) != seen.get(key):
                    home.say(f"{time.time():.2f}", key, json.dumps(now.get(key)))
            seen = now
        except Exception as e:
            home.say(f"{time.time():.2f}", "no answer", type(e).__name__)
        time.sleep(0.05)


@journey("limit.other-client", "limit.switch", "limit.safe", "usage.order", limit=420)
def claude_full(home):
    """Every login of Claude Code is used up until next week, three of Codex have a part of their week left, and Antigravity has nearly all of
    one that ends sooner. A long turn with agents and a shell in the background goes on in Codex, and so do two others. The login whose week
    ends first has room for two of them (2.5 points for each session at work, and a tenth stays free), so the next one takes the third. A
    session that is done stays where it is until the person writes to it. As one login of Codex after the other is used up, each session
    goes on with the next one in its own conversation. Only then it goes on in Antigravity."""
    home.login("claude", week=97, week_resets=116)
    home.login("codex", week=86, week_resets=40)
    home.login("agy", week=6, week_resets=30)
    more = [("claude", "ben", {"week": 100, "week_resets": 117, "out_of_credits": True}), ("claude", "carl", {"week": 100, "week_resets": 118, "out_of_credits": True}),
            ("codex", "ben", {"week": 70, "week_resets": 90}), ("codex", "carl", {"week": 76, "week_resets": 140})]
    folders = [home.login(client, f"{name}@example.com", f".{client}-{name}", **used) for client, name, used in more]
    home.begin()
    for (client, name, _), folder in zip(more, folders):
        home.vapor("harness", "add", "--provider", client, "--config-dir", str(folder), "--email", f"{name}@example.com")
    long = [["did", "read", f"src/part_{n}.rs", 150] if reads else ["did", "edit", f"src/part_{n}.rs", [" same", "-old", f"+new {n}"]] for n in range(1, 61) for reads in (1, 0)]
    home.plan(**{"Fix the upload": [["work", 1], ["say", "I look at every part."], *long, ["helpers", [["Check the retries", 600], ["Check the locks", 600]], "sleep 600"], ["work", 900]],
                 "Sort the photos": [["work", 900]], "Test the door": [["work", 900]],
                 "Write the letter": [["work", 1], ["say", "The letter is written."]], GOES_ON: [["work", 900]]})
    names = ["Fix the upload", "Sort the photos", "Test the door", "Write the letter"]
    done = threading.Event()
    threading.Thread(target=watch, args=(home, done), daemon=True).start()
    me = home.screen()
    me.sees("Cdx ana")  # The first login is called "Codex (default)" until Vapor has read whose it is. The line in the pane says the name.
    for name in names:
        home.start_session(name, "opus", "max")
    until(lambda: len(home.calls("prompt")) == 4 and any(r["step"] == "helpers" for r in home.calls("step")) and any(r["more"] == ["The letter is written."] for r in home.calls("step")),
          "not all four are where they belong", 60)
    time.sleep(3)
    old = {c["session"]: c for c in home.clients()}
    upload, letter = (next(s for s, c in old.items() if c["first"] == name) for name in ("Fix the upload", "Write the letter"))

    def told():
        """The texts that the clients got after the first ones, but not a message that was refused."""
        return [r for r in home.calls("prompt") if r["client"] != "claude"]

    def all_on(client, sessions, texts):
        """These sessions at work in this client, once its processes have so many texts."""
        def there():
            now = {c["session"]: c for c in home.clients() if c["client"] == client and c["state"] == "work"}
            return now if now.keys() == sessions and len(told()) == texts else None
        now = until(there, lambda: f"not all go on in {client}: {[(old[c['session']]['first'], c['client'], c['login'], c['state']) for c in home.clients()]}, {len(told())} texts instead of {texts}", 100)
        home.say("they went on after", *(f"{r['at'] - since:.0f} s" for r in told() if r["at"] > since), "with", sorted(c["login"] for c in now.values()))
        return now

    def handed(client):
        """The file that this client was told to read."""
        text = next(r["prompt"] for r in told() if r["pid"] == client["pid"])
        file = re.search(r"/[^`\s]+/handoff-\w+\.json", text)
        home.check(file, f"the text names no file: {text[:300]}")
        return json.loads(Path(file[0]).read_text())

    since = time.time()
    for name in names[:3]:
        home.tell(name, "steps", steps=[["limit", "week"]])
    home.say(f"{time.time():.2f}", "the limit")
    now = all_on("codex", old.keys() - {letter}, 3)
    done.set()
    me.picture("claude-full")
    spread = sorted(c["login"].split("@")[0] for c in now.values())
    home.check(spread == ["ana", "ana", "ben"], f"the three aren't spread over the logins as their weeks allow: {spread}")
    home.check([c["pid"] for c in home.clients() if c["client"] == "claude"] == [old[letter]["pid"]], "the session that is done didn't stay where it was")
    bundle = handed(now[upload])
    home.check("Fix the upload" in bundle["active_prompt"], f"the file names another request: {bundle['active_prompt']}")
    cut = bundle.get("background_note") or ""
    home.check("Background shells: `b" in cut and re.search("Background agents: `a[^.]+, `a", cut), f"the file doesn't name what ran in the background: {cut}")
    home.check("part_60.rs" in Path(bundle["staged_transcript_path"]).read_text(), "the file's conversation lacks the last step")
    me.tap("Fix the upload")
    home.front("Continued in Codex, " + now[upload]["login"], picture="in-codex")

    me.tap("Write the letter")
    home.front("The letter is written.")
    since = time.time()
    home.app.type("Shorten the letter")
    until(lambda: home.client(old[letter]["pid"])["typed"] == "Shorten the letter", "the words don't arrive in the session", 20)
    home.app.key("enter")
    now = all_on("codex", old.keys(), 4)
    home.check("Shorten the letter" in handed(now[letter])["active_prompt"], "the message got lost on the way")

    talks, texts = {s: c["id"] for s, c in now.items()}, 4
    for login in ("ana@example.com", "ben@example.com", "carl@example.com"):  # In the order in which their weeks end.
        weak = [strength(c) for c in now.values() if strength(c)[:2] != ("astra", "max")]
        home.check(not weak, f"a session got weaker in Codex: {weak}")
        home.check({s: c["id"] for s, c in now.items()} == talks, "a session goes on in another conversation")
        full = [s for s, c in now.items() if c["login"] == login]
        home.say(f"{len(full)} work on {login} when it is used up")
        since, texts = time.time(), texts + len(full)
        for s in full:
            home.tell(s, "steps", steps=[["limit", "week"]])
        now = all_on("agy" if login == "carl@example.com" else "codex", old.keys(), texts)
        me.picture(login.split("@")[0] + "-full")
    for s in now:
        home.tell(s, "steps", steps=[["say", "It is done."]])
    me.sees("4 done", within=60)
    me.picture("after")
    home.check(not comes(lambda: len(told()) != texts, 6), f"{len(told())} texts instead of {texts}")


def strength(client):
    """What a client was started as: its model, however it is written, its level, and whether Claude Code's ultracode is on."""
    model, level = choice(client["args"])
    settings = [value for name, value in zip(client["args"], client["args"][1:]) if name == "--settings"]
    return (next((name for name in ("opus", "astra") if name in str(model)), model), level,
            any('"ultracode":true' in value.replace(" ", "") for value in settings))


def weaker(now, was):
    """Whether a client has less than another one. One that names nothing runs Opus at the login's own level, `medium`."""
    levels = ["low", "medium", "high", "xhigh", "max"]
    return (now[0] or "opus") != (was[0] or "opus") or levels.index(now[1] or "medium") < levels.index(was[1] or "medium") or now[2] < was[2]


@journey("limit.switch", "limit.safe", "sessions.reopen", limit=290)
def after_update(home):
    """The first evening with a new release. Four sessions of 0.7.85 share a login: two that the person started, one from Vapor's prompt,
    and one that `vapor sessions resume` opened. After the update each one is closed and opened again by its ID. Then their login's week
    is used up, and all four go on with the other one, as strong as before."""
    me = Person(home, clients=("claude",), week=7, week_resets=108, out_of_credits=True)
    half = [["work", 1], ["say", "Half of it is done."], ["wait"]]
    home.plan(**{words: half for words in ("Fix the upload", "Sort the photos", "Write the letter", "Test the door")},
              **{"other half": [["work", 900]], GOES_ON: [["work", 3], ["say", "It is done."]]})
    strong = "--model", "opus", "--effort", "max", "--settings", '{"ultracode":true}'

    def now(talk):
        """The client that has this conversation open."""
        return next((c for c in home.clients() if c["id"] == talk), None)

    def closes(talk):
        home.tell(talk, "type", text="/exit")
        home.tell(talk, "key", key="enter")
        until(lambda: not now(talk), f"{talk} doesn't end")
        time.sleep(1.5)  # Vapor hears of it a moment later, and nobody types the next command sooner.

    def opens(talk, by):
        home.app.open(f"again-{talk[:4]}", ["vapor", "sessions", "resume", by], home.root / "work")
        return until(lambda: now(talk), lambda: f"`vapor sessions resume {by}` doesn't open the conversation: {home.app.text()[-300:]}", 30)

    upload, photos, door = (me.session(name, words, "claude", *strong) for name, words in
                            (("upload", "Fix the upload"), ("photos", "Sort the photos"), ("door", "Test the door")))
    me.act_old("/v1/dispatch", prompt="Write the letter", cwd=str(home.root / "work"), provider="claude")
    letter = home.client("Write the letter", 40)
    until(lambda: len([r for r in home.calls("step") if r["step"] == "say"]) == 4, "not all four end their first turn", 40)
    talks = {name: me.client(s)["id"] for name, s in (("upload", upload), ("photos", photos), ("door", door))}
    talks["letter"] = letter["id"]
    time.sleep(3)
    closes(talks["door"])
    opens(talks["door"], talks["door"])
    was = {name: strength(now(talk)) for name, talk in talks.items()}
    home.say("before the update they run:", was)
    screen = me.update()
    wrong = []
    for name, talk in talks.items():
        # Vapor keeps a session that it opened, so its own ID works, too. One that the person started leaves with its client.
        by = now(talk)["task"] if name in ("letter", "door") else talk
        closes(talk)
        client = opens(talk, by)
        if weaker(strength(client), was[name]):
            wrong.append(f"“{name}” was {was[name]} and comes back as {strength(client)}")
        home.tell(talk, "type", text="Do the other half")
        home.tell(talk, "key", key="enter")
    screen.picture("again")
    before = until(lambda: len(home.calls("prompt")) == 8 and 8, lambda: f"{len(home.calls('prompt'))} prompts instead of eight")
    second_login(home)
    time.sleep(3)
    here = {c["session"]: c for c in home.clients()}
    names = {now(talk)["session"]: name for name, talk in talks.items()}
    for c in here.values():
        home.tell(c["id"], "steps", steps=[["limit", "week", 108 * 3600]])
    since = time.time()

    def all_told():
        there = home.clients()
        return there if len(home.calls("prompt")) >= before + 4 and [c["login"] for c in there] == ["bea@example.com"] * 4 else None
    new = until(all_told, lambda: f"not all four go on by themselves: {[(names.get(c['session']), c['login'], c['state']) for c in home.clients()]}", 100)
    home.say("they went on after", *(f"{r['at'] - since:.0f} s" for r in home.calls("prompt")[before:]))
    home.check({c["session"] for c in new} == set(here), "a session was lost, or a new one came")
    wrong += [f"“{names[c['session']]}” was {was[names[c['session']]]} and goes on as {strength(c)}" for c in new if weaker(strength(c), was[names[c["session"]]])]
    home.say("at the end they run:", {names[c["session"]]: strength(c) for c in new})
    screen.picture("after")
    home.check(not comes(lambda: len(home.calls("prompt")) != before + 4, 6), f"{len(home.calls('prompt')) - before} texts for four sessions")
    home.check(not wrong, f"{len(wrong)} are weaker than before: {'; '.join(wrong)}")
    me.all_well()
