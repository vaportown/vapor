# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""The prompt and what it starts: the list of models, names, earlier prompts, selected text, a login without room, two Enters, and a restart
of the screen."""
import json
import sys
import time

from home import choice, comes, until
from journeys import journey


@journey("prompt.models", "prompt.choice", "prompt.start", limit=150)
def models(home):
    """Each client is picked in the list, with another model and a low effort. Then Up brings the prompts back."""
    for client in ("claude", "codex", "agy"):
        home.login(client)
    home.begin()
    home.wait_for_logins(3)
    me = home.screen()
    for client, name, model in (("claude", "Sonnet", "sonnet"), ("codex", "Sol", "sol"), ("agy", "Helium", "helium")):
        prompt = f"Write a {client} note"
        me.type(prompt)
        me.sees(prompt, "· Astra", "· persistent")  # The previous choice was for one start.
        me.key("tab")
        me.sees("MODELS", "Opus", "Astra", "Neon", "Mission", "EFFORT")
        me.picture(f"models-{client}")
        me.tap(name)
        me.sees(f"· {name}")
        me.tap("low")
        me.key("enter")  # It only chooses, and the prompt stays for the next one.
        me.misses("MODELS")
        me.sees(f"❯ {prompt}", f"· {name}", "· low")
        me.key("enter")
        me.sees(f"Started {name}")
        new = home.client(prompt)
        got = choice(new["args"])
        home.check(new["client"] == client and model in str(got[0]) and got[1] == "low", f"{name} low started {new['client']} with {got}")
    me.sees("3 idle")
    me.picture("three-started")
    for client in ("agy", "codex", "claude"):
        me.key("up")
        me.sees(f"❯ Write a {client} note")
    me.key("down", "down", "down")
    me.sees("Describe the work")


@journey("prompt.models", "prompt.start", "usage.actions", "queue.first", "queue.answer-once", "sessions.options", limit=120, new=True)
def grok(home):
    """Start Grok 5 Beta once at high effort, then check what happens if billing changes before the next launch."""
    home.login("codex")
    profile = home.login("grok", offers=["grok-4.7", "grok-5-beta"])
    home.approvals("off")
    home.begin()
    home.wait_for_logins(2)
    me = home.screen()
    me.sees("· Astra")
    # Usage reaches the ledger first. The verified login follows at the end
    # of the probe pass. Require the plan in the person's CLI before typing.
    def shows_plan():
        return any("grok" in line.lower() and "(Pro)" in line
                   for line in home.vapor("harness", "ls").splitlines())

    until(shows_plan, "Grok Build's plan was missing from the login list", 5)
    prompt = "Check the build"
    home.plan(**{prompt: [["ask", "Which target?", ["Mac", "Linux"]], ["say", "Build finished."]]})
    me.type(prompt)
    me.key("tab")
    me.sees("Grok 5 Beta", "EFFORT")
    home.check("Grok 5 Beta 5" not in me.text(), "the model picker repeated Grok's version")
    me.tap("5 Beta")
    me.tap("high")
    me.key("enter")
    for width in (40, 60, 80):
        me.size(width, 32)
        me.sees(prompt, "Grok 5 Beta", "high")
        me.picture("grok")
    home.check(not home.calls("prompt"), "resizing sent the draft")
    me.key("enter")
    me.sees("Started Grok 5 Beta", "· Astra", "↵ open")
    me.key("enter")  # Open the pane of the session that started.
    home.front("Grok 5 Beta received", prompt, picture="grok-start")
    started, = home.calls("prompt")
    home.check(started["client"] == "grok" and started["prompt"] == prompt and choice(started["args"]) == ("grok-5-beta", "high"),
               "Grok Build missed the prompt, model, or effort")
    home.front("Which target?", "Mac", "Linux", "Ctrl+Q answer", picture="grok-question")
    home.app.key("q", "ctrl")
    home.front("Esc back")
    home.app.key("right")
    home.front("↵ send")
    time.sleep(0.5)  # Questions wait for a reading interval before taking an answer.
    home.app.key("enter")
    text = home.front("Build finished.", picture="grok-answered")
    answer, = home.calls("program ended")
    home.check("Linux" in answer["text"] and "Ctrl+Q" not in text, "the answer didn't reach the Grok session")
    home.meter("grok", extra={"mode": "unlimited"})
    denied = home.run("vapor", "grok", "--here", "--", "Do not send")
    home.check(denied.returncode != 0 and "pay-as-you-go" in denied.stderr, "Grok launched after billing changed")
    home.check(len(home.calls("prompt")) == 1, "a second prompt reached a client")
    def refresh(extra):
        home.meter("grok", extra=extra)
        report = json.loads(home.vapor("harness", "refresh", "grok", "--json"))
        row, = report["logins"]
        home.check(report["complete"] and row["fresh"] and row["model"] == "grok-5-beta"
                   and row["additional_usage"] == extra, "The refresh missed the model or billing change")
        return row["state"]

    home.check(refresh({"mode": "limited", "usedCents": 100, "limitCents": 101}) == "blocked",
               "A small balance left on a larger cap let the login start")
    home.check(refresh({"mode": "limited", "usedCents": 0, "limitCents": 100}) == "ready",
               "A fresh reading with a low cap left the Grok login blocked")
    home.check(len(home.calls("prompt")) == 1, "Refreshing usage sent a prompt")
    prompt = "Check the label"
    (profile / "config.toml").write_text('[sandbox]\nprofile = "read-only"\n')
    receipt = home.vapor("dispatch", "--choice", "grok", "--json", "--prompt-stdin", text=prompt)
    task = json.loads(receipt)["task"]["id"]
    until(lambda: len(home.calls("prompt")) >= 2, "the dispatch didn't reach a client", 30)
    _, dispatched = home.calls("prompt")
    home.check(dispatched["client"] == "grok" and dispatched["prompt"] == prompt and choice(dispatched["args"])[0] == "grok-5-beta",
               "the model choice went to the wrong session")

    def launched_options():
        facets = json.loads(home.ask(f"/v1/tasks/{task}")).get("facets", {})
        if "vapor.launched" in facets:
            return facets.get("vapor.session_options")

    saved = until(launched_options, "the Grok launch did not reach Home")
    home.check(saved["mode"] == "plan" and saved["permissions"] in ("off", "no-copy:off")
               and not any(saved[action] for action in ("native_review", "launch_questions", "retries", "followup")),
               "Home lost the read-only limit when it saved the dispatched Grok session")


@journey("screen.select", "prompt.models", limit=100, new=True)
def select(home):
    """What somebody selects, copies, or cuts is on the clipboard, and the draft stays while it gets another model."""
    home.login("claude")
    home.begin()
    me = home.screen()
    me.sees("Describe the work")
    me.paste("Fix the upload\nThen run every test")
    me.select("the upload")
    me.sees("10 letters selected", "C copy")  # The column is narrow, so the key is ⌃C.
    me.picture("selected")
    me.key("ctrl+c")
    me.copied("the upload")
    me.sees("Copied 10 letters", "Fix the upload")
    me.tap("run every test")
    me.key("ctrl+a", "ctrl+k")
    me.copied("Then run every test")
    me.misses("run every test")
    me.key("ctrl+y")
    me.sees("Then run every test")
    me.key("tab")
    me.sees("MODELS", "choose")
    me.tap("Sonnet")
    me.key("enter")  # It only chooses.
    me.misses("MODELS")
    me.sees("· Sonnet", "Fix the upload", "Then run every test")
    me.key("ctrl+a", "ctrl+a", "super+c")
    me.copied("Fix the upload\nThen run every test")
    me.picture("copied")
    me.key("enter")
    me.sees("Started Sonnet")
    new = home.client("Fix the upload")
    home.check(new["first"] == "Fix the upload\nThen run every test", f"the client got “{new['first']}”")


@journey("prompt.names", limit=100)
def names(home):
    home.login("claude")
    home.login("codex")
    home.begin()
    me = home.screen()
    me.type("Ask ben@home.example @s")
    me.sees("@ PICK", "@sol", "@sonnet")
    me.picture("names")
    me.type("ol")
    me.key("enter")
    me.sees("Started Sol")
    new = home.client("Ask ben")
    home.check(new["first"] == "Ask ben@home.example", f"the client got “{new['first']}”")
    home.check("sol" in str(choice(new["args"])[0]), f"it runs {choice(new['args'])}")
    notes = home.root / "work" / "notes"
    notes.mkdir(exist_ok=True)
    (notes / "upload-plan.md").write_text("Try it twice.\n")
    me.type("Follow @uplo")
    me.sees("@notes/upload-plan.md")
    me.picture("files")
    me.key("tab", "enter")  # The file stays in the prompt, and the second key starts it.
    me.sees("Started Astra")
    new = home.client("Follow")
    home.check(new["client"] == "codex", "the one-off model changed the next session")
    home.check(new["first"] == "Follow @notes/upload-plan.md", f"the client got “{new['first']}”")


@journey("prompt.names", limit=100)
def commands(home):
    """A command does what its key does, and any other word after a slash goes to the client. A draft behind a model that nobody has waits."""
    home.login("claude")
    home.begin()
    me = home.screen()
    me.type("/")
    me.sees("/ COMMANDS", "/model", "/clear")
    me.picture("commands")
    me.type("effort low")
    me.key("enter")
    me.sees("· low", "Describe the work")
    me.type("/review the last change")
    me.key("enter")
    me.sees("Started Opus low")
    new = home.client("/review")
    home.check(new["first"] == "/review the last change", f"the client got “{new['first']}”")
    home.check(choice(new["args"])[1] == "low", f"it runs {choice(new['args'])}")
    me.type("Fix the upload")
    me.key("home")
    me.type("/model sonet ")
    me.key("enter")
    me.sees("❯ /model sonet Fix the upload", "/model doesn't know sonet.")
    me.picture("no-such-model")
    me.key("left", "backspace", "backspace")
    me.type("net")
    me.key("enter")  # It only takes the name.
    me.sees("❯ Fix the upload", "· Sonnet")
    me.key("enter")
    me.sees("Started Sonnet")
    new = home.client("Fix the upload")
    home.check(new["first"] == "Fix the upload", f"the client got “{new['first']}”")
    home.check("sonnet" in str(choice(new["args"])[0]), f"it runs {choice(new['args'])}")


@journey("prompt.models", limit=100)
def used_up(home):
    home.login("claude", five=100, five_resets=1.5)
    home.begin()
    home.wait_for_logins(1)
    me = home.screen()
    me.sees("· Opus", "back at")
    me.type("Fix the upload")
    me.key("enter")
    me.sees("No login has room for", "Fix the upload")
    me.picture("used-up")
    home.check(not home.calls("prompt"), "a client got the prompt although its login is used up")


@journey("prompt.voice", limit=60)
def speak(home):
    """Nobody can speak to this machine. The screen says why, and the prompt goes on as before."""
    if sys.platform == "darwin":
        return  # There the program would ask for the microphone.
    home.login("claude")
    home.begin()
    me = home.screen()
    me.sees("Describe the work")
    home.check("oice" not in me.text(), "a machine that can't listen offers the key to speak")
    me.type("/voice")
    me.key("enter")
    me.sees("Voice needs a Mac")
    me.picture("no-voice")
    me.type("Fix the upload")
    me.key("enter")
    me.sees("Started Opus")
    new = home.client("Fix the upload")
    home.check(new["first"] == "Fix the upload", f"the client got “{new['first']}”")


@journey("prompt.default", "prompt.start", "screen.restart", limit=150, new=True)
def start_with_astra(home):
    """Change the subscription order, start Claude once, and reopen Home with Astra."""
    home.login("claude")
    home.login("codex")
    home.window = (80, 40)
    home.begin()
    home.wait_for_logins(2)
    me = home.screen()
    me.size(*home.window)
    me.sees("· Astra")
    me.key("f4", "n")
    me.tap("Home starts with")
    me.sees("Default subscription order", "Move a client to the front")
    me.tap("Claude → Codex → Antigravity → Grok")
    me.sees("Subscription order saved")
    me.key("esc", "esc")
    me.sees("· Opus")
    me.key("tab")
    me.sees("MODELS", "Astra")
    me.tap("Astra")
    me.sees("Codex default", "· Astra")
    me.key("ctrl+s")
    me.sees("Astra saved for Codex.", "Home starts with Claude Code.", "Esc, F4, then N")
    me.picture("saved")
    me.key("esc", "f4")
    me.sees("New sessions")
    me.key("n")
    me.sees("Home starts with", "Claude → Codex → Antigravity → Grok")
    me.tap("Home starts with", row=-1)
    me.sees("HOME STARTS WITH", "( ) Codex")
    me.tap("Codex → Claude → Antigravity → Grok")
    me.sees("Subscription order saved")
    me.picture("changed")
    me.key("esc", "esc")
    me.sees("· Astra")
    me.type("Review the release")
    me.key("tab")
    me.sees("MODELS")
    me.tap("Opus")
    me.key("enter", "enter")
    me.sees("Started Opus")
    home.check(home.client("Review the release")["client"] == "claude", "the one-off session didn't use Claude")
    me.sees("· Astra")
    me.end()
    again = home.screen("again")
    again.sees("· Astra")
    again.picture("reopened")
    again.type("Fix the upload")
    again.key("enter")
    again.sees("Started Astra")
    started = home.client("Fix the upload")
    model, _ = choice(started["args"])
    home.check(started["client"] == "codex" and "astra" in str(model), "the next session didn't use Astra")


@journey("prompt.default", limit=120)
def stands_in(home):
    """The default has no room. The prompt names an equal model on another client and says why, and Enter starts that one."""
    home.login("codex", five=100, five_resets=1.5)
    home.login("claude")
    home.login("agy")
    home.begin()
    home.wait_for_logins(3)
    me = home.screen()
    me.sees("· Opus", "Codex is full until")
    me.picture("stands-in")
    me.type("Fix the upload")
    me.key("enter")
    me.sees("Started Opus")
    new = home.client("Fix the upload")
    got = choice(new["args"])
    home.check(new["client"] == "claude" and "opus" in str(got[0]), f"Opus started {new['client']} with {got}")


@journey("prompt.default", limit=100)
def stays(home):
    """With "Switch logins" off, nothing stands in for a default without room. It says so, and Enter starts nothing."""
    home.login("codex", five=100, five_resets=1.5)
    home.login("claude")
    home.begin()
    home.wait_for_logins(2)
    home.vapor("settings", "switch-logins", "off")
    me = home.screen()
    me.sees("· Astra", "back at")
    me.picture("stays")
    me.type("Fix the upload")
    me.key("enter")
    me.sees("No login has room for", "Fix the upload")
    home.check(not home.calls("prompt"), "a client got the prompt although nobody chose it")


@journey("prompt.start", "screen.restart", limit=120)
def two_enters(home):
    """The second Enter comes before the first one is answered. Then the screen ends with a prompt that wasn't sent."""
    home.login("claude")
    home.begin()
    me = home.screen()
    me.type("Fix the upload")
    me.key("enter")
    home.app.key("enter")
    home.app.key("enter")
    home.client("Fix the upload")
    until(lambda: home.calls("step") and home.calls("step")[-1]["step"] == "say", "the session isn't done")
    home.check(len(home.calls("prompt")) == 1, f"three Enters sent {len(home.calls('prompt'))} prompts")
    me.type("Then write the notes")
    me.key("tab")
    me.tap("Sonnet")
    me.sees("· Sonnet")  # The list has the name before the tap has arrived, too.
    me.end()
    again = home.screen("again")
    again.sees("❯ Then write the notes", "· Sonnet")
    again.picture("after-restart")


@journey("prompt.start", limit=60)
def preview(home):
    """The list beside the prompt shows the new session. Enter opens that session."""
    home.login("claude")
    home.begin()
    me = home.screen()
    me.size(156, 60)
    for prompt in ("Fix the upload", "Write the notes"):
        me.type(prompt)
        me.key("enter")
        me.sees("Started")
        home.check(comes(lambda: any(prompt in row[50:] for row in me.rows()[:6]), 5), f"the list doesn't show “{prompt}”")
        me.picture("started")
        me.key("enter")
        home.front(prompt)
