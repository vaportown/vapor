# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The daemon goes away and comes back. No session may notice."""
import json, time

from home import comes, until
from journeys import journey


@journey("queue.answer-once", "screen.letters", limit=150)
def away_and_back(home):
    """One session works on, one waits for an answer, and the person writes a prompt."""
    home.login("claude")
    home.login("codex")
    home.approvals("off")
    home.begin()
    home.plan(**{"Sort the photos": [["work", 8], ["say", "All of them are sorted."]],
                 "Clean the build": [["run", "rm -rf build", "Start from nothing"], ["say", "Clean."]]})
    me = home.screen()
    home.start_session("Sort the photos", "opus")
    home.start_session("Clean the build", "astra")
    me.sees("rm -rf build", "Allow once")
    pids = until(lambda: len(both := {c["pid"] for c in home.clients()}) == 2 and both, "the clients don't start")
    took = home.stop("vapord")
    home.check(took < 5, f"the daemon needed {took:.1f} s to stop")
    me.sees("The daemon isn't running")
    me.picture("away")
    me.type("Write the notes")
    me.sees("Write the notes")
    until(lambda: any(c["first"] == "Sort the photos" and c["state"] == "idle" for c in home.clients()), "the session doesn't end its work without the daemon")
    home.start_daemon()
    me.sees("rm -rf build", "Allow once", "Write the notes", within=30)
    home.check(comes(lambda: "1 done" in me.text(), 15), "a session that ended its turn while the daemon was away stays “working”")
    me.misses("The daemon isn't running")
    me.picture("back")
    again = [r["args"] for r in home.calls("called") if {"resume", "--resume"} & {*r["args"]}]
    home.check(not again and {c["pid"] for c in home.clients()} == pids, f"a client was started again: {again}")
    me.tap("Allow once")
    until(lambda: any(r["client"] == "codex" and r["step"] == "say" for r in home.calls("step")), "the answer doesn't arrive after the daemon came back", 20)
    me.misses("rm -rf build", cols=54)
    home.check(len(home.calls("answered")) + sum(bool(r["allow"]) for r in home.calls("hook")) == 1, "the request got more than one answer")
    me.key("enter")
    home.client("Write the notes")


@journey("approvals.judge", "queue.answer-once", limit=120)
def asked_while_away(home):
    """The judge sees only the two menus that still wait when the daemon comes back."""
    home.login("claude")
    home.login("codex")
    home.begin()
    home.set("judge", [{"when": "make check", "decision": "approve", "rationale": "It runs the tests of this folder."}])
    home.plan(**{"Run the tests": [["work", 8], ["run", "make check", "See whether they pass"], ["say", "All of them pass."]]})
    me = home.screen()
    sessions = [home.start_session(f"Run the tests with {model}", model) for model in ("opus", "astra")]
    home.plan(**{"Decide by hand": [["work", 8], ["run", "make check-manual"]]})
    by_hand = home.start_session("Decide by hand", "astra")
    until(lambda: len(home.clients()) == 3, "the clients don't start")
    home.act(do="open", session=by_hand)
    home.stop("vapord")
    until(lambda: [c["state"] for c in home.clients()] == ["menu"] * 3, "the clients don't ask", 20)
    home.front("make check-manual")
    home.app.key("n")
    until(lambda: home.client("Decide by hand")["state"] == "idle", "the client didn't take the refusal")
    home.start_daemon()
    me.misses("The daemon isn't running")
    allowed = comes(lambda: len([r for r in home.calls("step") if r["step"] == "say"]) == 2, 30)
    me.picture("asked")
    if not allowed:
        why = [r.get("rationale") or r["state"] for s in sessions
               for r in json.loads(home.ask(f"/v1/tasks/{s}/approvals"))["approvals"]]
        home.check(False, f"the person has to answer what a judge would have allowed: {why}")
    home.check(len(home.calls("judge answers")) == 2, "each request needs exactly one judgment")
    manual = [r for r in home.calls("answered") if r["command"] == "make check-manual"]
    home.check(len(manual) == 1 and not manual[0]["choice"].startswith("Yes"), "the person's refusal was lost")
    home.check(not any("check-manual" in r["prompt"] for r in home.calls("manager turn")
                       if "whether Vapor approves a coding agent" in r["prompt"]), "the judge got the answered request")
    answers = [r["client"] for r in home.calls("answered") if r["command"] == "make check"]
    answers.extend(r["client"] for r in home.calls("hook") if r["allow"])
    home.check(sorted(answers) == ["claude", "codex"], f"the clients got these answers: {answers}")


@journey("approvals.judge", "queue.answer-once", limit=120, new=True)
def allowed_while_away(home):
    """The person allows a request while the daemon is away. Claude Code's hook still waits, and no judge gets the request."""
    home.login("claude")
    home.begin()
    home.set("judge", [{"when": "make check", "decision": "approve", "rationale": "It runs the tests of this folder."}])
    home.plan(**{"Run the tests": [["work", 8], ["run", "make check", "See whether they pass"], ["say", "All of them pass."]]})
    me = home.screen()
    session = home.start_session("Run the tests", "opus")
    home.client("Run the tests")
    home.act(do="open", session=session)
    home.stop("vapord")
    until(lambda: home.client("Run the tests")["state"] == "menu", "the client doesn't ask", 20)
    home.front("make check")
    time.sleep(1)  # A person reads it first.
    home.app.key("enter")
    until(lambda: home.client("Run the tests")["state"] == "idle", "the client didn't take the yes")
    home.start_daemon()
    me.misses("The daemon isn't running")
    # Left alone it would wait for a minute.
    until(lambda: home.calls("hook unheard"), "the daemon doesn't answer the hook", 30)
    asked = [r for r in home.calls("manager turn") if "whether Vapor approves a coding agent" in r["prompt"]]
    home.check(not asked, "a judge got the request that the person had allowed")
    states = [r["state"] for r in json.loads(home.ask(f"/v1/tasks/{session}/approvals"))["approvals"]]
    home.check(states == ["answered"], f"the record of the request says {states}")
