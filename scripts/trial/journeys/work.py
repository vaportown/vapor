# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Work that outlives a worker and a service restart."""
import json

from home import comes, until
from journeys import journey


@journey("work.request", limit=150, new=True)
def transfer(home):
    """The person moves one request between sessions. Only a receipt can clear an uncertain upload."""
    home.login("claude")
    home.begin()
    first, second = "Plan an upload", "Inspect the result"
    home.plan(**{first: [["work", 900]], second: [["work", 900]]})

    def work(*args):
        return json.loads(home.vapor("work", *args, "--json"))["items"]

    def session(words):
        home.start_session(words, "opus")
        return home.client(words)["task"]

    writer = session(first)
    home.check(work() == [], "starting a session added a request")
    start = ("start", "upload", "Upload once", "Read the response", "--session", writer)
    record = work(*start)[0]["record"]
    number = str(record["id"])
    home.check(work(*start)[0]["record"] == record, "a retry started a second request")
    work("pending", number, "1", "post", "Upload")
    reader = session(second)
    move = ("transfer", number, "2", "session", reader)
    work(*move)
    home.stop("vapord")
    home.start_daemon()
    moved = work(*move)[0]["record"]
    home.check(moved["revision"] == 3 and moved["owner"] == {"session": reader}, "the transfer was lost or repeated")
    home.check(work("--session", writer) == [], "the old session kept the request")
    home.check(moved["pending"] == ["post", "Upload"], "the new session lost the outstanding action")
    refused = home.run("vapor", "work", "finish", number, "3", "Done")
    home.check(refused.returncode != 0 and work()[0]["record"] == moved, "an uncertain upload looked complete")
    work("resolve", number, "3", "post", "Found one upload")
    work("finish", number, "4", "One upload")
    home.check(work() == [], "the request stayed open")
    home.check(len(work("show", number)[0]["history"]) == 4, "the history lost or repeated an edit")


@journey("work.request", "field.project", "missions.stop", limit=180, new=True)
def round_trip(home):
    """A paused mission keeps the request. A replacement decision blocks it until the returning session uses the new number."""
    home.login("claude")
    home.begin()
    first, brief = "Inspect a delayed upload", "Watch for duplicate submissions"
    home.set("manager", [{"when": brief, "status": "Waiting for a report.", "next_check": 3600, "done": False, "actions": []}])
    home.plan(**{first: [["work", 900]], "vapor work show": [["say", "I see the assignment."]]})
    home.start_session(first, "opus")
    client = home.client(first)
    session = client["task"]
    mission = json.loads(home.vapor("mission", "create", brief, "--json"))["id"]
    home.vapor("mission", "pause", mission)

    def paused():
        shown = json.loads(home.vapor("mission", "show", mission, "--json"))
        home.check(shown["status"] == "paused", "a transfer resumed the mission")

    def work(*args):
        return json.loads(home.vapor("work", *args, "--json"))["items"][0]

    def decision(text, *flags):
        board = json.loads(home.vapor("field", "decide", "upload.retry", text, *flags, "--json"))
        return str(board["entries"][0]["id"])

    def notices():
        return [r["prompt"] for r in home.calls("prompt") if r["conversation"] == client["id"]
                and f"vapor work show {number}" in r["prompt"]]

    paused()
    old = decision("Retry after timeout.")
    number = str(work("start", "upload", "One upload", "Inspect the response", "--session", session)["record"]["id"])
    work("rely", number, "1", "upload.retry", old)
    move = ("transfer", number, "2", "mission", mission)
    home.check(work(*move)["record"] == work(*move)["record"], "a retry changed the mission assignment")
    paused()
    home.check(not work("--mission", mission)["blockers"], "a current decision blocked the request")
    new = decision("Read the receipt before retrying.", "--replaces", old)
    blocked = work("--mission", mission)
    home.check("upload.retry" in blocked["card"]["status"], "the first stale citation did not reach the mission")
    home.check(home.run("vapor", "work", "finish", number, "3", "Done").returncode != 0, "a stale decision counted")
    back = ("transfer", number, "3", "session", session)
    returned = work(*back)["record"]
    home.check(returned["owner"] == {"session": session} and work(*back)["record"] == returned, "the return was lost or repeated")
    paused()
    home.check(not notices(), "the notice interrupted a busy turn")
    home.tell(first, "steps", steps=[["say", "The first turn is over."]])
    until(notices, "the returning session never heard of its assignment", 45)
    work(*back)
    home.check(not comes(lambda: len(notices()) > 1, 4), "one assignment started two turns")
    work("rely", number, "4", "upload.retry", new)
    result = work("finish", number, "5", "One upload")
    home.check(result["record"]["result"] == "One upload" and len(notices()) == 1, "the repair or the notice was lost")
