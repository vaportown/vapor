# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Work that outlives a worker and a service restart."""
import json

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
