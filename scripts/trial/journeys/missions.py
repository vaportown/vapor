# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Missions: from a brief to the archive, with a manager of one client and a worker of another."""
import json, re, sqlite3, time

from home import Miss, choice, comes, until
from journeys import journey
from rex import TERMINAL


@journey("missions.chat", "sessions.live", "queue.person-answers", limit=210, new=True)
def read_an_edit(home):
    """Read an assignment in both panes, then inspect a rename in the independent session asking for permission."""
    home.login("claude")
    home.begin()
    home.screen()
    home.wait_for_logins(1)
    topic = "Compare the nightly builds"
    first = topic + ". " + "Measure startup and record the cold run. " * 7 + "Include the last target."
    brief = first + "\nOnly publish a report after the closing review."
    worker = "Compare the parser"
    assignment = worker + " on all targets. " + "Read every startup report. " * 5 + "Include the skipped job."
    start = {"do": "start", "client": "claude", "model": "opus", "effort": None, "brief": assignment}
    home.set("manager", [{"when": topic, "status": "Comparing startup times.", "next_check": 3600, "done": False, "actions": [start]}])
    chat, task = "You are the chat of a Vapor mission", "Suggest a clearer title"
    home.plan(**{chat: [["say", "I can see the nightly builds."]], task: [["work", 900]], worker: [["work", 900]]})
    mission = json.loads(home.vapor("mission", "create", brief, "--json"))["id"]
    home.act(do="open", session=mission)
    home.client(chat, 90)
    home.front("Mission chat", "F6 Details", picture="chat-summary")
    home.app.key("f6")
    home.front("BRIEF", "Include the last target.", "after the closing review.", "Esc close", picture="whole-brief")
    # Ask for the first check while the person reads. The manager may already have started it.
    try:
        home.act(do="mission", id=mission, act="check_now")
    except Miss as miss:
        if "A check is already running" not in str(miss):
            raise
    hired = home.client(worker, 90)
    home.front("BRIEF", "Workers")
    home.app.key("tab")
    home.front("Include the skipped job.", "Esc close", picture="others-assignment")
    home.app.key("esc")
    home.front("Mission chat", "F6 Details")
    home.act(do="open", session=hired["task"])
    home.front("Worker ·", "F6 Details")
    home.app.key("f6")
    home.front("ASSIGNMENT", "Include the skipped job.", "Esc close", picture="own-assignment")
    home.app.key("esc")
    home.front("Worker ·", "F6 Details")

    session = home.start_session(task, "opus")
    home.client(task)
    home.act(do="open", session=session)
    home.front("F6 Details")
    home.app.type("Keep my draft")
    home.front("Keep my draft")
    command = f"vapor mission edit {mission} --title 'Nightly build comparisons'"
    home.tell(task, "steps", steps=[["shell", command], ["say", "I proposed a title."]])
    home.front("Apply this mission edit?", "Ctrl+Q answer", picture="review")
    home.app.key("q", "ctrl")
    home.front("Esc back")
    home.app.key("f6")
    home.front("F6 fold", "←→ choose", "Saved title", "Nightly build comparisons", "Include the last target.", "Reject", picture="whole-edit")
    # Moving between the edit and its choices must leave Allow once unselected.
    home.app.key("down")
    home.front("F6 fold", "↑↓")
    home.app.key("up")
    home.front("F6 fold", "←→ choose")
    time.sleep(0.5)  # Let the guard for newly drawn answers expire.
    home.app.key("enter")
    home.front("F6 fold", "choose an answer first.", picture="no-default-answer")
    home.app.key("esc")
    home.front("F6 expand")
    home.app.key("esc")
    home.front("Keep my draft", "Ctrl+Q answer")
    shown = json.loads(home.vapor("mission", "show", mission, "--json"))
    home.check(shown["title"].startswith(topic), "reading or folding the edit approved it")


@journey("missions.list", "missions.wait", "missions.any-client", "missions.stop", limit=330)
def from_brief_to_archive(home):
    home.login("claude")
    home.login("codex", "lee@example.com")
    # Exercise a Claude Code mission chat with a Codex worker.
    home.subscription_order("claude", "codex", "agy")
    home.begin()
    home.set("manager", [
        {"when": "Keep the suite green", "status": "One worker fixes a screen test.", "next_check": 1200, "done": False,
         "actions": [{"do": "start", "client": "codex", "model": "astra", "effort": None, "brief": "Fix the screen test at 80 columns"}]},
        {"when": "Keep the suite green", "status": "The screen test is fixed.", "next_check": 3600, "done": False, "actions": []}])
    home.plan(**{"Fix the screen test": [["work", 3], ["say", "The test waits for the second frame."]]})
    me = home.screen()
    me.sees("Describe the work", "Opus")
    me.type("Keep the suite green")
    me.key("tab")
    me.tap("Mission")
    me.picture("board")
    me.key("tab", "enter")
    me.sees("1 active", "Keep the suite green")
    me.picture("new")
    worker = home.client("Fix the screen test", 200)
    model, effort = choice(worker["args"])
    home.check(worker["client"] == "codex" and "astra" in str(model) and effort == "max", f"the worker is {worker['client']} with {model} {effort}")
    home.check(not home.client("You are the chat of a Vapor mission")["suggests"], "Claude Code still suggests prompts in the mission's chat")
    row = r"Keep the suite green .*?"
    home.check(comes(lambda: re.search(row + "working", me.text()), 20), "its row doesn't say that it works")
    me.picture("worker")
    me.size(156, 60)
    me.sees("The screen test is fixed.", within=90)
    home.check(comes(lambda: any(re.search(row + r"\d[ap]\b", line) for line in me.rows()), 20),
               "its row doesn't say when the next check is")
    me.picture("after-its-worker")
    me.tap("1 active")
    me.key("right")
    me.sees("Open chat", "Pause", "Check now", "Archive")
    me.picture("opened")
    me.sees("USAGE", " ana ", " lee ")
    me.tap("Pause")
    me.sees("paused")
    me.picture("paused")
    turns = len(home.calls("manager turn"))
    me.tap("Archive")
    me.sees("1 archived")
    me.picture("archived")
    me.key("esc")
    me.misses("Keep the suite green", cols=52)
    home.check(not comes(lambda: len(home.calls("manager turn")) > turns, 5), "a manager works for an archived mission")
    home.check(len([r for r in home.calls("prompt") if "Fix the screen test" in r["prompt"]]) == 1, "the worker's brief was sent more than once")


@journey("missions.recover", "sessions.rex-untouched", limit=90, new=True)
def superseded_opening(home):
    """A worker's first opening failed. After a restart the daemon has its receipt but the task points elsewhere."""
    home.start_rex()

    def open_pane(name, command):
        group, tab = home.app.open("Worker", command, home.root / "work", group=name)
        return group, tab, home.app.pane()["block_id"]

    def panes():
        return {(g, t, b) for g, _, tabs in home.app.tree() for t, _, blocks in tabs for b, _ in blocks}

    def process(group, block):
        return home.app.call(TERMINAL + "process", session_id=group, block_id=block)

    error = ["sh", "-c", "echo 'This session was closed or is already running.'; exit 1"]
    group, tab, failed = open_pane("Renamed", error)
    open_pane("Renamed", error)  # Same title and output, but the person opened it.
    _, _, live = open_pane("Renamed", ["sleep", "120"])
    other, _, personal = open_pane("❖ Missions", error)
    _, _, moved = open_pane("❖ Missions", error)
    until(lambda: (process(group, failed).get("last_exit") or {}).get("exit_code") == 1, "the opening didn't fail")
    pid = until(lambda: (process(group, live).get("child") or {}).get("pid"), "the other program didn't start")
    keep = panes() - {(group, tab, failed)}
    front = home.app.front_tab()
    # What the previous daemon saved before it lost the reply from Rex.
    at = int(time.time())
    file = home.root / ".local/state/vapor/rex-groups.json"
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(json.dumps({"missions": {"id": group}, "session_panes": {
        failed: [group, at], live: [group, at], personal: [other, at], moved: [group, at]}}))
    home.start_daemon()
    until(lambda: all(w["window_id"] != tab for w in home.app.views[group]["windows"]), "the failed opening stayed", 50)
    home.check(panes() == keep and home.app.front_tab() == front, "another pane changed or took focus")
    home.check(process(group, live)["child"]["pid"] == pid, "the running worker changed")


@journey("missions.limit", limit=400)
def at_its_limit(home):
    """A mission comes to its limit, and the person types a higher one. Later nobody can count what it used, and the person lets it go on.
    Vapor asks once each time, and no worker starts before the answer."""
    home.login("claude")
    home.begin()
    turn = {"when": "Keep the suite green", "next_check": 3600, "done": False}
    start = lambda brief: {"do": "start", "client": "claude", "model": "opus", "effort": None, "brief": brief}
    finish = lambda brief: home.tell(brief, "steps", steps=[["say", "It is fixed."]])
    starts = lambda brief, within: comes(lambda: [c for c in home.clients() if brief in c["first"]], within)
    home.set("manager", [{**turn, "status": "Two workers, one after the other.", "actions": [start("Fix the screen test"), start("Fix the parser")]}])
    home.plan(**{brief: [["work", 2], ["say", "I read it first."], ["work", 900]] for brief in ("Fix the screen test", "Fix the parser", "Fix the lexer")})
    me = home.screen()
    me.sees("Describe the work", "Opus")
    me.type("Keep the suite green")
    me.key("tab")
    me.tap("Mission")
    me.key("tab", "enter")
    me.sees("1 active", "Keep the suite green")
    # The manager looks at a new mission after two minutes, but at once when the person changes it.
    home.vapor("mission", "edit", "Keep the suite green", "--limit", "2")
    home.client("I read it first.", 200)
    me.sees("of its 2 fuel", "Raise the limit, wait, or pause?", within=60)
    me.picture("asks-at-its-limit")
    finish("Fix the screen test")
    home.check(not starts("Fix the parser", 10), "a worker starts at the limit")
    me.tap("Other…")
    me.type("500")
    me.key("enter")
    me.misses("Raise the limit", cols=54)
    home.client("Fix the parser", 60)

    # Nothing else reads this column, so only the count breaks.
    with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as db:
        db.execute("ALTER TABLE used_days RENAME COLUMN output TO elsewhere")
    me.sees("Vapor can't count what this mission used", "Go on without the count", within=200)
    me.picture("asks-without-a-count")
    home.set("manager", [{**turn, "status": "Another worker fixes the lexer.", "actions": [start("Fix the lexer")]}])
    finish("Fix the parser")
    until(lambda: [r for r in home.calls("manager answers") if "Fix the lexer" in str(r["answer"])], "the manager gets no turn", 90)
    home.check(not starts("Fix the lexer", 10), "a worker starts although nobody can count")
    me.size(156, 60)
    # The mission title can wrap on its card and also name the question.
    me.tap("Open mission")
    me.sees("nothing new starts", "waits for the count", "at least")
    me.picture("opened-without-a-count")
    me.tap("Go on without the count", row=-1)
    home.client("Fix the lexer", 60)
    me.sees("Goes on without a count of its fuel.")
    me.picture("goes-on")
    with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as db:
        db.execute("ALTER TABLE used_days RENAME COLUMN elsewhere TO output")
    me.misses("Goes on without a count of its fuel.", "at least", within=60)
    me.picture("counts-again")
