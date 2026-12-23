# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The daemon goes away and comes back. No session may notice."""
import json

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
    me.misses("rm -rf build")
    home.check(len(home.calls("answered")) + sum(bool(r["allow"]) for r in home.calls("hook")) == 1, "the request got more than one answer")
    me.key("enter")
    home.client("Write the notes")


@journey("approvals.judge", limit=120)
def asked_while_away(home):
    """Two clients ask for the tests while the daemon is away. Once it is back, a judge allows them as at any other time."""
    home.login("claude")
    home.login("codex")
    home.begin()
    home.set("judge", [{"when": "make check", "decision": "approve", "rationale": "It runs the tests of this folder."}])
    home.plan(**{"Run the tests": [["work", 8], ["run", "make check", "See whether they pass"], ["say", "All of them pass."]]})
    me = home.screen()
    sessions = [home.start_session(f"Run the tests with {model}", model) for model in ("opus", "astra")]
    until(lambda: len(home.clients()) == 2, "the clients don't start")
    home.stop("vapord")
    until(lambda: [c["state"] for c in home.clients()] == ["menu"] * 2, "the clients don't ask", 20)
    home.start_daemon()
    me.misses("The daemon isn't running")
    allowed = comes(lambda: len([r for r in home.calls("step") if r["step"] == "say"]) == 2, 30)
    me.picture("asked")
    why = [r["rationale"] for s in sessions for r in json.loads(home.ask(f"/v1/tasks/{s}/approvals"))["approvals"]]
    home.check(allowed, f"the person has to answer what a judge would have allowed: {why}", finding=79)
