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


# Hours until the first login has room again, rounded up to a whole minute: 110 to 170 seconds. The service reads each login 180 seconds
# after its start and every 180 seconds from then on, and it plans no reading for a reset. A later one would be seen at 360 seconds.
SOON = 110 / 3600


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
    ana = home.login("claude", week_resets=24, five_resets=SOON)
    add = second_claude(home, week_resets=48)
    home.login("codex", week_resets=72)
    home.begin()
    home.vapor(*add)
    home.plan(**{"Fix the upload": [*turn(1), ["work", 900]], GOES_ON: turn(2, 7200)})
    me = home.screen()
    home.start_session("Fix the upload", "opus", "max")
    first = here = home.client("Fix the upload")
    ran = [strength(first)]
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
        ran.append(strength(here))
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
    home.check([r[:2] for r in ran] == [("opus", "max"), ("opus", "max"), ("astra", "max"), ("opus", "max")], f"the session got weaker on the way: {ran}")


@journey("limit.switch", "limit.wait", "limit.safe", limit=330)
def four_sessions(home):
    """Four sessions share a login when it is used up, and each goes on once with the next one. That one is used up, too, so they
    wait together. After the first login's reset each goes on once more."""
    ana = home.login("claude", week_resets=24, five_resets=SOON)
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


@journey("limit.switch", "limit.safe", "sessions.reopen", limit=290, new=True)
def after_update(home):
    """The first evening with a new release. Four sessions of 0.7.85 share a login: two that the person started, one from Vapor's prompt,
    and one that `vapor sessions resume` opened. After the update each one is closed and opened again by its ID. Then their login's week
    is used up, and all four go on with the other one, as strong as before."""
    home.set("reports", True)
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
