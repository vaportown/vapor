# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""What needs the person: permission requests and questions, answered on Vapor's screen."""
from home import Miss, comes, until
from journeys import journey

CLEAN = {"Clean the build": [["run", "rm -rf build", "Start from nothing"], ["work", 1], ["say", "The build is clean."]]}
MODELS = {"claude": "opus", "codex": "astra", "agy": "neon"}


def answers(home):
    """Every answer that reached a client, however it came: (client, its choice)."""
    return [(r["client"], r["choice"]) for r in home.calls("answered")] + [(r["client"], "hook") for r in home.calls("hook") if r["allow"]]


@journey("queue.first", "queue.answer-once", "approvals.off", limit=150)
def allow_once(home):
    """Each client asks for the same command, and the person allows it once on the screen."""
    for client in MODELS:
        home.login(client)
    home.approvals("off")
    home.begin()
    home.plan(**CLEAN)
    me = home.screen()
    me.sees("Describe the work")
    for client, model in MODELS.items():
        home.start_session("Clean the build", model)
        me.sees("rm -rf build", "Allow once", "Reject")
        me.picture(client)
        me.tap("Allow once")
        me.misses("Allow once")
        until(lambda: any(r["client"] == client and r["step"] == "say" for r in home.calls("step")), f"{client} doesn't go on", 20)
        got = [choice for who, choice in answers(home) if who == client]
        if len(got) != 1 or not (got[0] == "hook" or got[0].startswith("Yes")):
            raise Miss(f"{client} got {got}")


@journey("queue.next", "queue.person-answers", limit=150)
def reject(home):
    """Two sessions ask. The first request is rejected with the keyboard, and the next one takes its place."""
    for client in ("claude", "codex"):
        home.login(client)
    home.approvals("off")
    home.begin()
    home.plan(**CLEAN, **{"Publish the notes": [["run", "git push origin notes", "Share them"], ["say", "Published."]]})
    me = home.screen()
    me.sees("Describe the work")
    me.type("Rename the")
    home.start_session("Clean the build", "opus")
    me.sees("rm -rf build")
    home.start_session("Publish the notes", "astra")
    me.sees("git push origin notes")
    me.type(" settings page")
    me.sees("Rename the settings page")
    me.picture("two-need-you")
    if answers(home):
        raise Miss(f"typing in the prompt answered a request: {answers(home)}")
    me.tap("Reject")
    me.sees("git push origin notes", "Rename the settings page")
    me.misses("rm -rf build")
    me.tap("Reject")
    me.misses("Reject")
    me.picture("both-rejected")
    until(lambda: len(answers(home)) == 2, lambda: f"the clients got {answers(home)}")
    if any(choice == "hook" or choice.startswith("Yes") for _, choice in answers(home)):
        raise Miss(f"a rejected request was allowed: {answers(home)}")


@journey("queue.changed", "queue.answer-once", limit=120)
def changed(home):
    """The request changes in its pane at the moment in which the person answers the old one."""
    home.login("codex")
    home.approvals("off")
    home.begin()
    home.plan(**CLEAN)
    me = home.screen()
    home.start_session("Clean the build", "astra")
    me.sees("rm -rf build", "Allow once")
    where = me.place("Allow once")
    me.act("taps while the request changes")
    home.tell("Clean the build", "menu", command="rm -rf /srv/data")
    home.app.click(*where)
    me.sees("rm -rf /srv/data")
    me.picture("changed")
    if answers(home):
        raise Miss(f"the answer to the old request went to the new one: {answers(home)}")
    me.tap("Reject")
    until(lambda: len(answers(home)) == 1, "the new request can't be answered")


@journey("queue.answer-once", limit=150)
def two_screens(home):
    """Two screens show the same question. One answers it while the other one has half an answer in its field."""
    home.login("codex")
    home.approvals("off")
    home.begin()
    home.plan(**{"Name the page": [["ask", "What should the settings page be called?"], ["say", "It has a name."]]})
    me, other = home.screen(), home.screen("other")
    home.start_session("Name the page", "astra")
    me.sees("What should the settings page be called?")
    other.sees("What should the settings page be called?")
    me.tap("Write an answer")
    me.type("Preferences, bec")
    other.tap("Write an answer")
    other.type("Settings")
    other.key("enter")
    other.misses("What should the settings page be called?")
    me.sees("It no longer waits for an answer. Esc closes this.", "Preferences, bec")
    me.type("ause it is clearer")
    me.picture("answered-elsewhere")
    me.key("enter")
    me.key("esc")
    me.misses("It no longer waits for an answer.")
    said = [r["text"] for r in home.calls("program ended")]
    if len(said) != 1 or "Settings" not in said[0] or "Preferences" in said[0]:
        raise Miss(f"the session got {said}")
    if len(home.calls("prompt")) != 1:
        raise Miss("the rest of the answer started a session")


@journey("queue.show-all", limit=120)
def long_command(home):
    """A command that doesn't fit counts only after all of it was on the screen."""
    home.login("claude")
    home.approvals("off")
    home.begin()
    rows = "\n".join(f"rm -f build/part-{n:02}.o" for n in range(1, 13))
    home.plan(**{"Clean the parts": [["run", rows, "Remove every part"], ["say", "The parts are gone."]]})
    me = home.screen()
    home.start_session("Clean the parts", "opus")
    me.sees("Show all")
    me.picture("cut")
    if "Allow once" in me.text():
        raise Miss("it offers Allow once before the whole command was on the screen")
    me.tap("Show all")
    me.sees("rm -f build/part-12.o")
    me.picture("whole")
    me.tap("Allow once")
    until(lambda: len(answers(home)) == 1, "the answer didn't arrive")


@journey("queue.unsure", limit=90)
def cut_off(home):
    """Commands that are longer than the pane: nobody can answer them before they were on a screen, only open them."""
    home.login("claude")
    home.login("codex")
    home.begin()
    rows = "\n".join(f"rm -f build/part-{n:02}.o" for n in range(1, 81))
    home.plan(**{"Clean the parts": [["run", rows, "Remove every part"], ["say", "The parts are gone."]]})
    me = home.screen()
    home.start_session("Clean the parts", "opus")
    home.start_session("Clean the parts again", "sol")
    until(lambda: [c["state"] for c in home.clients()] == ["menu"] * 2, "the clients don't ask")
    told = comes(lambda: me.text().count("◆") >= 2, 20)
    me.picture("items")
    home.check(told, "nobody hears that a session waits whose request is longer than its pane", finding=72)
    home.check("Allow once" not in me.text(), "it offers Allow once for a command that nobody can read")
    me.tap("Clean the parts again")
    home.front("part-80.o")
