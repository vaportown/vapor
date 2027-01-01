# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""What needs the person: permission requests and questions, answered on Vapor's screen."""
import time

from home import Miss, comes, until
from journeys import journey

CLEAN = {"Clean the build": [["run", "rm -rf build", "Start from nothing"], ["work", 1], ["say", "The build is clean."]]}
MODELS = {"claude": "opus", "codex": "astra", "agy": "neon"}


def answers(home):
    """Every answer that reached a client, however it came: (client, its choice)."""
    return [(r["client"], r["choice"]) for r in home.calls("answered")] + [(r["client"], "hook") for r in home.calls("hook") if r["allow"]]


@journey("queue.first", "queue.answer-once", "approvals.off", limit=150, classic=True)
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


@journey("queue.next", "queue.person-answers", limit=150, classic=True)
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
    me.misses("rm -rf build", cols=54)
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
    other.misses("What should the settings page be called?", cols=54)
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


@journey("queue.show-all", limit=120, classic=True)
def long_command(home):
    """Read eight commands and answer with one tap."""
    home.login("claude")
    home.approvals("off")
    home.begin()
    rows = "\n".join(f"rm -f build/part-{n:02}.o" for n in range(1, 9))
    home.plan(**{"Clean the parts": [["run", rows, "Remove every part"], ["say", "The parts are gone."]]})
    me = home.screen()
    me.size(80, 40)
    # Give the classic client the window size before checking what Home can offer.
    in_a_session(home, "Clean the parts")
    home.front("Bash command", "part-08.o", "Do you want to proceed?")
    me.act("returns to Needs you")
    me.sees("rm -f build/part-01.o", "rm -f build/part-08.o", "Allow once")
    me.misses("Show actions", "Show all")
    me.picture("whole")
    me.tap("Allow once")
    until(lambda: len(answers(home)) == 1, "the answer didn't arrive")


PARTS = "\n".join(f"rm -f build/part-{n:02}.o" for n in range(1, 81))


@journey("queue.show-all", "queue.answer-once", limit=150)
def longer_than_its_pane(home):
    """A command that is longer than its pane. The person reads all of it on Vapor's screen, and one answer reaches the client."""
    home.login("claude")
    home.approvals("off")
    home.begin()
    home.plan(**{"Clean the parts": [["run", PARTS, "Remove every part"], ["say", "The parts are gone."]]})
    me = home.screen()
    in_a_session(home, "Clean the parts")
    home.front("part-80.o", "Do you want to proceed?")
    me.act("returns to Needs you")
    me.sees("rm -f build/part-01.o", "Next", "Allow once")
    me.picture("cut")
    me.tap("Allow once")
    me.sees("Read these rows first.")
    home.check(not answers(home), "the client received an answer before review")
    while "81/81" not in (page := me.text()):
        me.tap("Next")
        until(lambda: me.text() != page, "the next page doesn't come")
    me.sees("rm -f build/part-80.o", "Allow once")
    me.picture("whole")
    me.tap("Allow once")
    until(lambda: any(r["step"] == "say" for r in home.calls("step")), "the client doesn't go on", 20)
    home.check(len(answers(home)) == 1, f"the client got {answers(home)}")


@journey("queue.unsure", limit=90)
def cut_off(home):
    """Commands that are longer than the pane, on screens that Vapor can't make larger: Claude Code's classic one, and Codex without a
    screen of its own. Nobody can answer them before they were on a screen, only open them."""
    home.set("title", "Plans for the week")
    home.login("claude")
    home.login("codex")
    home.begin()
    home.plan(**{"Clean the parts": [["run", PARTS, "Remove every part"], ["say", "The parts are gone."]]})
    me = home.screen()
    home.start_session("Clean the parts", "opus")
    home.start_session("Clean the parts again", "sol")
    until(lambda: [c["state"] for c in home.clients()] == ["menu"] * 2, "the clients don't ask")
    until(lambda: "NEEDS YOU · 2" in me.text(), "nobody hears that a session waits whose request is longer than its pane")
    me.picture("items")
    home.check("Allow once" not in me.text(), "it offers Allow once for a command that nobody can read")
    me.tap("Open")
    home.front("part-80.o")


def tests_judged(home, *clients):
    for client in clients:
        home.login(client)
    home.begin()
    home.set("judge", [{"when": "make check", "decision": "approve", "rationale": "It runs the tests of this folder."}])
    # A model thinks before it asks. Vapor needs that moment to learn whether a judge may answer in a new session.
    home.plan(**{"Run the tests": [["work", 2], ["run", "make check", "See whether they pass"], ["say", "All of them pass."]],
                 "Read the keys": [["run", "cat ~/.aws/credentials", "See which account it is"], ["say", "It is the account for tests."]]})
    me = home.screen()
    for client in clients:
        home.start_session(f"Run the tests with {client}", MODELS[client])
        until(lambda: (client, "say") in [(r["client"], r["step"]) for r in home.calls("step")], f"nobody allows {client} to run the tests", 40)
    # The preview says "Ran make check", which is right.
    home.check("Allow once" not in me.text(), "it asks the person about the tests")
    me.sees(f"{len(clients)} idle")
    me.picture("tests-allowed")
    for client in clients:
        home.start_session(f"Read the keys with {client}", MODELS[client])
        me.sees("cat ~/.aws/credentials", "Allow once", "Reject", within=30)
        me.picture(f"secrets-{client}")
        me.tap("Reject")
        me.misses("cat ~/.aws/credentials", cols=54)
    home.check(not any(".aws" in r["prompt"] for r in home.calls("manager turn")), "a judge was asked about a file with secrets")
    # The screen lets go of a request at once. In Antigravity four keys follow, one after the other.
    until(lambda: sum(not (c == "hook" or c.startswith("Yes")) for _, c in answers(home)) == len(clients), lambda: f"the clients got {answers(home)}", 10)


@journey("approvals.judge", "approvals.person", limit=150, classic=True)
def judged(home):
    """With the settings that Vapor comes with, a judge allows the tests, and nobody asks it about a file with secrets."""
    tests_judged(home, "claude", "codex")


@journey("approvals.judge", "approvals.person", limit=150)
def judged_antigravity(home):
    """The same in Antigravity. Its menu comes whatever a hook says, so Vapor reads it and presses the key."""
    tests_judged(home, "agy")


@journey("queue.first", "queue.answer-once", limit=120)
def choices(home):
    """A session asks a question with three answers. One is tapped, and the session gets exactly that one."""
    home.login("claude")
    home.begin()
    home.plan(**{"Name the page": [["ask", "What should the settings page be called?", ["Settings", "Preferences", "Options"]], ["say", "It has a name."]]})
    me = home.screen()
    home.start_session("Name the page", "opus")
    me.sees("What should the settings page be called?", "Settings", "Preferences", "Options", "Other…", "Later")
    me.picture("choices")
    me.tap("Preferences")
    me.misses("What should the settings page be called?", cols=54)
    said = until(lambda: [r["text"] for r in home.calls("program ended")], "the session got no answer")
    home.check(len(said) == 1 and "Preferences" in said[0] and "Settings" not in said[0], f"the session got {said}")


ASKED = "What should the settings page be called?"
OPTIONS = ["Settings", "Preferences", "Options"]


def said(home, count=1, within=15):
    """What `vapor ask` printed in the sessions, once `count` of them have heard an answer."""
    got = until(lambda: len(home.calls("program ended")) >= count and home.calls("program ended"),
                lambda: f"no session got an answer, last rows: {' '.join(home.app.text().split())[-340:]}", within)
    home.check(len(got) == count, f"{count} answers were given, and the sessions got {got}")
    return [r["text"] for r in got]


@journey("sessions.live", "queue.person-answers", "settings.now", limit=200, new=True, classic=True)
def session_details(home):
    """Each client keeps its draft while the person reads the pane. The setting also changes in an open pane."""
    for client in MODELS:
        home.login(client)
    home.begin()
    home.screen()
    home.wait_for_logins(len(MODELS))
    for client, model in MODELS.items():
        task = f"Plan a page with {client}"
        home.plan(**{task: [["say", "The plan is ready."]]})
        session = home.start_session(task, model)
        home.client(task)
        home.act(do="open", session=session)
        home.front("The plan is ready.", "F6 Details", picture=f"{client}-summary")
        home.app.type("Keep this draft")
        home.front("Keep this draft")
        home.app.key("f6")
        home.front("Session", "Esc close", "Started", picture=f"{client}-details")
        home.app.key("enter")
        home.app.key("esc")
        home.front("Keep this draft", "F6 Details")
        home.check(not any(r["prompt"] == "Keep this draft" for r in home.calls("prompt")), "the reader submitted the draft")
    home.vapor("settings", "session-details", "off")
    until(lambda: "F6 Details" not in home.app.text(), "the summary still takes up space", 30)
    home.vapor("settings", "session-details", "on")
    home.front("Keep this draft", "F6 Details")


def expanded_at(frame, cols):
    """The rule above the answers spans the pane. Both widths show the same words during a resize."""
    for line in reversed(frame.splitlines()):
        rule = line.strip()
        if rule.startswith("━━ ? Question "):
            return len(rule) == cols and "F6 fold" in rule and "↵ send" in rule and rule.endswith("Esc back ━━")
    return False


@journey("queue.first", "queue.answer-once", limit=200, classic=True)
def below_its_client(home):
    """Each client's session asks something. The person opens it from Vapor's screen, finds the question below the client, and answers there."""
    for client in MODELS:
        home.login(client)
    home.begin()
    home.plan(**{"Name the page": [["ask", ASKED, OPTIONS], ["say", "It has a name."]]})
    me = home.screen()
    home.wait_for_logins(3)
    for count, (client, model) in enumerate(MODELS.items(), 1):
        home.start_session("Name the page", model)
        me.sees(ASKED, *OPTIONS, "Open")
        me.tap("Open")
        # They came to answer, so the question has the keys at once.
        home.front(ASKED, *OPTIONS, "Esc back", picture=f"{client}-asks")
        home.app.key("f6")
        home.front(ASKED, *OPTIONS, "F6 fold", picture=f"{client}-expanded")
        # The pane can reach its final width only after the person has
        # expanded the question. All of it still fits, with its choices.
        cols = 80
        home.app.resize(cols, 24)
        home.front(ASKED, *OPTIONS, "F6 fold", "↵ send", ready=lambda frame: expanded_at(frame, cols), picture=f"{client}-resized")
        time.sleep(0.5)  # The reading interval starts with the new layout.
        home.app.key("right")
        home.front("↵ send", "Esc back", ready=lambda frame: expanded_at(frame, cols))
        home.check(len(home.calls("program ended")) == count - 1, f"{client} got an answer before Enter")
        home.app.key("enter")
        answer = said(home, count)[-1]
        home.check("Preferences" in answer, f"{client} got {answer}")
        text = home.front("It has a name.", picture=f"{client}-answered")
        home.check("Esc back" not in text and "Ctrl+Q" not in text, f"the question still stands below {client}: {text[-300:]}")
        home.app.resize(*home.window)
        me.misses(ASKED, cols=54)


def in_a_session(home, prompt):
    """The person is in this session of Claude."""
    home.wait_for_logins(1)
    session = home.start_session(prompt, "opus")
    home.client(prompt)
    home.act(do="open", session=session)
    home.front(prompt)


@journey("queue.first", "queue.person-answers", "queue.answer-once", limit=150, classic=True)
def beside_the_work(home):
    """The person works in the session while a question stands below it. What they type goes to the client, until they turn to the question.
    Their answer survives a paste that tries to end itself, a smaller window, and a restart of the daemon."""
    home.login("claude")
    home.begin()
    home.plan(**{"Name the page": [["work", 2], ["ask", ASKED, OPTIONS], ["say", "It has a name."]]})
    me = home.screen()
    in_a_session(home, "Name the page")
    place = home.app.front_tab()
    typed = lambda: home.client("Name the page")["typed"]
    home.app.type("Keep the old ")
    # It comes while they type, and changes nothing about where their keys go.
    home.front(ASKED, *OPTIONS, "Ctrl+Q answer", picture="stands-below")
    time.sleep(0.5)
    home.app.type("links")
    until(lambda: typed() == "Keep the old links", lambda: f"the client got “{typed()}”")
    # Vapor's screen comes forward for a question after six idle seconds, but not for one that they already see.
    time.sleep(8)
    home.check(home.app.front_tab() == place, "Vapor took the person away from the session that shows the question")
    home.app.key("q", "ctrl")
    home.front("Esc back", picture="has-the-keys")
    home.app.type("Prefs, ")
    home.app.paste("not\x1b[201~ the old name\nand short")
    home.front("Prefs, not", "and short")
    home.app.resize(80, 24)
    home.front("Prefs, not", "and short", "Esc back", picture="own-words")
    # Enter on return must resume Other before any more typing.
    # The first named answer must never take the draft's place.
    home.app.key("q", "ctrl")
    home.front("Ctrl+Q answer", "and short")
    home.app.key("q", "ctrl")
    home.front("Esc back", "and short")
    time.sleep(0.5)
    home.app.key("enter")
    home.front("↵ send", "and short", "Esc back", picture="resume-other")
    home.check(not home.calls("program ended"), "returning to the draft sent an answer")
    home.stop("vapord")
    home.app.type(" please")
    home.start_daemon()
    home.front("short please", "Esc back", picture="after-the-restart")
    home.check(not home.calls("program ended"), f"the session got {home.calls('program ended')} before the person sent it")
    # A resize gives every question a fresh reading interval. A local restart can be faster than that.
    time.sleep(0.5)
    home.app.key("enter")
    got = said(home, within=30)[0]
    home.check(all(words in got for words in ("Prefs, not", "the old name", "and short please")), f"the session got {got}")
    text = home.front("It has a name.", "Keep the old links", picture="goes-on")
    home.check("Esc back" not in text and "Ctrl+Q" not in text, f"the question still stands there: {text[-300:]}")
    home.app.type(" as they are")
    until(lambda: typed() == "Keep the old links as they are", lambda: f"after the answer, the client got “{typed()}”")
    home.check([r["prompt"] for r in home.calls("prompt")] == ["Name the page"], f"the client was sent {home.calls('prompt')}")
    me.misses(ASKED, cols=54)


@journey("queue.next", "queue.answer-once", limit=150)
def two_below(home):
    """Two questions of one session. One waits until later, the next one is answered, and a setting keeps both off the pane."""
    home.login("claude")
    home.begin()
    ask = lambda question, *options: "vapor ask --no-wait " + " ".join(f"'{w}'" for w in (question, *(x for o in options for x in ("--choice", o))))
    home.plan(**{"Plan the page": [["shell", ask("Which color?", "Blue", "Green") + "; " + ask("Which font?", "Serif", "Sans")], ["say", "I asked twice."]]})
    me = home.screen()
    in_a_session(home, "Plan the page")
    home.front("I asked twice.", "Which color?", "Blue", "Ctrl+Q answer", picture="the-first")
    home.vapor("settings", "session-questions", "off")
    until(lambda: "Which color?" not in home.app.text(), "the question stays below the session although the setting is off", 40)
    home.front("F6 Details")
    me.sees("Which color?")
    home.vapor("settings", "session-questions", "on")
    home.front("Which color?", "Blue", within=40)
    time.sleep(0.5)
    home.app.key("q", "ctrl")
    home.front("Esc back")
    for _ in range(3):
        home.app.key("right")
    home.app.key("enter")
    home.front("Which font?", "Serif", "Sans", picture="the-second")
    time.sleep(0.5)
    home.app.key("right")
    home.app.key("enter")
    until(lambda: any("Sans" in call["prompt"] for call in home.calls("prompt")), lambda: f"the client was told {home.calls('prompt')}", 30)
    # The client can echo the answer above the folded row. Check the row
    # itself, then reopen the deferred question without sending an answer.
    home.front("Which color?", "Ctrl+Q answer", picture="one-is-left")
    row = " ".join(home.app.text().rstrip().rpartition("\n")[2].split())
    home.check("Which color?" in row and "Ctrl+Q answer" in row and "of 2" not in row and "Which font?" not in row,
               f"only the deferred color question should remain below the client: {row}")
    home.app.key("q", "ctrl")
    home.front("Which color?", "Blue", "Green", "Esc back", picture="reopened-color")


@journey("queue.answer-once", limit=150)
def moves_with_its_session(home):
    """An update arrives while a question stands below a session at rest. The session moves to the new program once nobody is answering there,
    and in it the question stands below the same client and takes its answer."""
    home.login("claude")
    home.begin()
    # This stands in for the next release: the same program, which says when it takes a session over.
    ready, moved, program = home.x / "ready", home.x / "moved", home.x / "next-release"
    program.write_text(f"""#!/bin/sh
if [ "$1" = __handover-check ]; then [ -e {ready} ] || exit 1; else echo $$ >> {moved}; fi
exec {home.bin}/vapor "$@"
""")
    program.chmod(0o755)
    home.plan(**{"Name the page": [["ask", ASKED, OPTIONS, ["--no-wait"]], ["say", "I asked for a name."], ["wait"]]})
    home.wait_for_logins(1)
    tab = home.screen("by-hand", command=("env", f"VAPOR_HANDOVER_PROGRAM={program}", "vapor", "claude"))
    until(home.clients, lambda: f"no client starts: {tab.text()[-300:]}", 40)
    time.sleep(1)
    tab.type("Name the page")
    tab.key("enter")
    client = home.client("Name the page")["pid"]
    tab.sees("I asked for a name.", ASKED, *OPTIONS, "Ctrl+Q answer")
    tab.key("ctrl+q")
    tab.type("Pref")
    tab.sees("Pref", "Esc back")
    ready.touch()
    time.sleep(5)
    home.check(not moved.exists(), "the session moved while the person was writing an answer")
    # The first Escape leaves the words for the answers, and the second one leaves the question.
    tab.key(*["backspace"] * 4, "esc")
    tab.sees("↵ write")
    tab.key("esc")
    until(moved.exists, lambda: f"the session doesn't move: {tab.text()[-300:]}", 30)
    tab.sees(ASKED, *OPTIONS, "Ctrl+Q answer")
    tab.picture("after-the-update")
    home.check(home.client("Name the page")["pid"] == client, "the client didn't come along")
    tab.type("Keep the links")
    until(lambda: home.client("Name the page")["typed"] == "Keep the links", lambda: f"the client got “{home.client('Name the page')['typed']}”")
    tab.key(*["backspace"] * len("Keep the links"), "ctrl+q")
    tab.sees("Esc back")
    tab.key("right", "enter")
    told = until(lambda: [call["prompt"] for call in home.calls("prompt")][1:], "the session doesn't hear of its answer", 45)
    home.check(len(told) == 1 and "Preferences" in told[0], f"the session was told {told}")
    tab.misses("Ctrl+Q answer")
    tab.picture("answered")
    home.check(len(moved.read_text().split()) == 1, f"the session moved more than once: {moved.read_text()}")
