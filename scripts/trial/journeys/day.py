# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Days with several usage limits. Nobody touches a session after its first prompt, and every one of them finishes."""
import json
import time

from home import choice, comes, until
from journeys import journey
from journeys.limits import moved
from journeys.update import second_login
from update import Person

GOES_ON = "ontinu"  # It is in every text with which Vapor carries a turn on, and in no first prompt.


def second_claude(home, **more):
    ben = home.login("claude", "ben@example.com", ".claude-ben", **more)
    return "harness", "add", "--provider", "claude", "--config-dir", str(ben), "--email", "ben@example.com"


def five_end(folder):
    """When the five hours of the login in this folder end, by the reading that Vapor has. The client's refusal names the same time, because
    a limit never moves the end of its window."""
    return json.loads((folder / "trial.json").read_text())["five_resets"]


def turn(step, *seconds):
    """What one login gets done: a step, and then its five hours are used up for these seconds."""
    return [["work", 5], ["say", f"Step {step} is done."], *(["limit", "five", s] for s in seconds)]


@journey("limit.switch", "limit.other-client", "limit.wait", "limit.safe", limit=330)
def one_session(home):
    """Two logins of Claude Code, then Codex, a wait until the first login has room again, and back to it."""
    ana = home.login("claude", week_resets=24, five_resets=130 / 3600)
    add = second_claude(home, week_resets=48)
    home.login("codex", week_resets=72)
    home.begin()
    home.vapor(*add)
    home.plan(**{"Fix the upload": [*turn(1), ["work", 900]], GOES_ON: turn(2, 7200)})
    me = home.screen()
    home.start_session("Fix the upload", "opus", "max")
    first = here = home.client("Fix the upload")
    ran = [choice(first["args"])]
    me.tap("Fix the upload")
    home.front("Fix the upload")

    def goes_on(step, client, login, says, *seconds, within=60):
        """The next process takes the session over, says so in the pane, and gets one text."""
        nonlocal here
        here = moved(home, here, client, within)
        home.check(here["login"] == login, f"step {step} is on {here['login']}")
        home.check((here["session"], here["task"]) == (first["session"], first["task"]), f"step {step} belongs to another session")
        home.front(says, picture=f"step-{step}")
        lines = [line for line in home.app.text().splitlines() if line.startswith("── Continued")]
        home.check(len(lines) == step - 1 and says in lines[-1], f"after the move to step {step} the pane says: {lines}")
        ran.append(choice(here["args"]))
        until(lambda: len(home.calls("prompt")) >= step, f"nobody tells it to go on with step {step}", 45)
        home.plan(**{GOES_ON: turn(step + 1, *seconds)})
        home.check(len(home.calls("prompt")) == step, f"Vapor typed more than one text before step {step}")

    until(lambda: any(r["step"] == "say" for r in home.calls("step")), "step 1 isn't done")
    back = five_end(ana)
    home.tell("Fix the upload", "steps", steps=[["limit", "five", back - time.time() - 1]])
    goes_on(2, "claude", "ben@example.com", "Continued on ben@example.com", 7200)
    goes_on(3, "codex", "ana@example.com", "Continued in Codex, ana@example.com")
    until(lambda: here["pid"] in [c["pid"] for c in home.clients() if c["state"] == "limit"], "Codex reaches no limit", 30)
    home.front("No login has room", picture="waits")
    me.sees("Fix the upload", "limit")
    me.picture("waits")
    goes_on(4, "claude", "ana@example.com", "Continued in Claude Code, ana@example.com", within=240)
    late = home.calls("prompt")[3]["at"] - back
    home.say(f"it went on {late:.0f} s after the reset")
    home.check(0 <= late < 90, f"it went on {late:.0f} s after the reset")
    me.sees("1 done", within=40)
    me.picture("after")
    home.check(not comes(lambda: len(home.calls("prompt")) > 4, 8), "Vapor typed something after the last answer")
    home.vapor("msg", "send", first["session"], "Look at the log, too", "--mode", "main")
    until(lambda: "Look at the log, too" in home.calls("prompt")[-1]["prompt"], "a message for the session doesn't arrive", 45)
    time.sleep(3)
    home.check(len(home.calls("prompt")) == 5, "the message arrived more than once")
    home.say("the models and levels, step by step:", ran)
    home.check(ran[1] == ran[3] == ran[0] and "astra" in str(ran[2][0]) and ran[2][1] == "max", f"the session got weaker on the way: {ran}")


@journey("limit.switch", "limit.wait", "limit.safe", limit=330)
def four_sessions(home):
    """Four sessions share a login when it is used up, and each goes on once with the next one. That one is used up, too, so they
    wait together. After the first login's reset each goes on once more."""
    ana = home.login("claude", week_resets=24, five_resets=150 / 3600)
    add = second_claude(home, week_resets=48)
    home.begin()
    home.vapor(*add)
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
    for login, within in (("ben@example.com", 90), ("ana@example.com", 260)):
        before = len(home.calls("prompt"))
        seconds = five_end(ana) - time.time() - 1 if before == 4 else 7200
        for c in here:
            home.tell(c["session"], "steps", steps=[["say", "Half of it is done."], ["limit", "five", seconds]])
        here = until(lambda: all_on(login), lambda: f"not all four go on with {login}: {[(c['login'], c['state']) for c in home.clients()]}", within)
        me.picture(login.split("@")[0])
        home.check({c["session"] for c in here} == sessions, "a session was lost, or a new one came")
        told = [r["pid"] for r in home.calls("prompt")[before:]]
        home.check(sorted(told) == sorted(c["pid"] for c in here), f"{len(told)} texts for four sessions")
    home.check(not comes(lambda: len(home.calls("prompt")) > 12, 6), "a session was told to go on more than once")


def ran(client):
    """What a client was started as: whether it has Opus, its level, and whether Claude Code's ultracode is on."""
    model, level = choice(client["args"])
    settings = [value for name, value in zip(client["args"], client["args"][1:]) if name == "--settings"]
    return "opus" in str(model), level, any('"ultracode":true' in value.replace(" ", "") for value in settings)


@journey("limit.switch", "limit.safe", "sessions.reopen", limit=290, new=True)
def after_update(home):
    """The first evening with a new release. Four sessions of 0.7.85 share a login, with Opus, `max`, and ultracode. After the update each
    one is closed and opened again by its ID. Then their login's week is used up, and all four go on with the other one, as strong as before."""
    home.set("reports", True)
    me = Person(home, clients=("claude",), week=7, week_resets=108, out_of_credits=True)
    work = {"upload": "Fix the upload", "photos": "Sort the photos", "letter": "Write the letter", "door": "Test the door"}
    home.plan(**{words: [["work", 1], ["say", "Half of it is done."], ["wait"]] for words in work.values()},
              **{"other half": [["work", 900]], GOES_ON: [["work", 3], ["say", "It is done."]]})
    strong = "--model", "opus", "--effort", "max", "--settings", '{"ultracode":true}'
    old = [me.session(name, words, "claude", *strong) for name, words in work.items()]
    talks = {s.id: me.client(s)["id"] for s in old}
    until(lambda: len([r for r in home.calls("step") if r["step"] == "say"]) == 4, "not all four end their first turn", 40)
    screen = me.update()
    wrong, again = [], {}
    for s in old:
        s.tab.type("/exit")
        s.tab.key("enter")
        until(lambda: not any(c["pid"] == s.pid for c in home.clients()), f"“{s.name}” doesn't end")
        tab = home.screen(f"again-{s.name}", command=("vapor", "sessions", "resume", s.id))
        c = until(lambda: next((c for c in home.clients() if c["id"] == talks[s.id]), None),
                  lambda: f"“{s.name}” doesn't come back with its conversation: {tab.text()[-300:]}", 30)
        again[s.name] = c
        if ran(c) != (True, "max", True):
            wrong.append(f"“{s.name}” comes back as {ran(c)}: {c['args']}")
        tab.type("Do the other half")
        tab.key("enter")
    screen.picture("again")
    until(lambda: len(home.calls("prompt")) == 8, lambda: f"{len(home.calls('prompt'))} prompts instead of eight")
    second_login(home)
    time.sleep(3)
    for c in again.values():
        home.tell(str(c["pid"]), "steps", steps=[["limit", "week", 108 * 3600]])
    since = time.time()

    def all_told():
        there = home.clients()
        return there if len(home.calls("prompt")) >= 12 and [c["login"] for c in there] == ["bea@example.com"] * 4 else None
    new = until(all_told, lambda: f"not all four go on by themselves: {[(c['login'], c['state'], c['first']) for c in home.clients()]}", 100)
    home.say("they went on after", *(f"{r['at'] - since:.0f} s" for r in home.calls("prompt")[8:]))
    wrong += [f"“{c['first'][:40]}” goes on as {ran(c)}: {c['args']}" for c in new if ran(c) != (True, "max", True)]
    screen.picture("after")
    home.check(not comes(lambda: len(home.calls("prompt")) != 12, 6), f"{len(home.calls('prompt')) - 8} texts for four sessions")
    home.check(not wrong, f"{len(wrong)} are weaker than before: {'; '.join(wrong)}")
    me.all_well()
