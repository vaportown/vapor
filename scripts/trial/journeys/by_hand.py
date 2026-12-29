# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Sessions that somebody starts by hand, with `vapor claude` typed in a pane or in another terminal."""
import subprocess, sys, time

from home import MAC, Miss, comes, until
from journeys import journey
from rex import TERMINAL, App

PROMPT = 54  # Sessions occupy one column to the right of the prompt at 120 by 40.


def shell(home):
    """A pane as Rex's app opens one: the person's own shell, and no name that anybody chose."""
    # On a Mac, Rex starts a shell by `login`, and that one goes to the real home of whoever runs this.
    command = {"command": [home.env["SHELL"], "-l"]} if MAC else {}
    return {"block": {"flavor": TERMINAL + "shell", "options": {"cwd": str(home.root / "work"), **command}}}


def ready(app):
    """Waits for the prompt of the shell in front, because some shells throw away what comes earlier."""
    until(lambda: app.text().rstrip().endswith(("$", "%", "#")), lambda: f"no prompt of a shell in front, but {app.text()[-200:]!r}")


def window(home, cols, rows):
    """A new window of Rex's app."""
    door = home.root / ("Library/Application Support/rex" if MAC else "run/rex") / "server.sock"
    return App(str(door), cols, rows)


def tab(home, group, app=None):
    """A new tab in a group of the person's own. Returns the group and the tab."""
    app = app or home.app
    found = next((id for id, name, _ in app.tree() if name == group), None) or app.call("session.create", label=group)["session_id"]
    app.show(found, app.call("session.new_window", session_id=found, layout=shell(home))["window_id"])
    ready(app)
    return app.front_tab()


def split(home):
    """A new pane beside the one in front. Returns it. The next keys go there."""
    app = home.app
    app.call("session.new_split", session_id=app.shown, anchor_id=app.front()[1], direction="horizontal", side="after", layout=shell(home), focus=True)
    ready(app)
    return app.front()[1]


def types(home, words, app=None):
    """Into the pane in front, with Return."""
    home.say("types in front:", words)
    (app or home.app).type(words)
    (app or home.app).key("enter")


def tree(home):
    """Says how Rex stands, for whoever reads why something is wrong."""
    home.say("Rex has", [(name, [(t, [label for _, label in panes]) for _, t, panes in tabs]) for _, name, tabs in home.app.tree()])


def listed(me, *words):
    """Where these words stand in the list, from the top. Those that aren't there are None."""
    rows = [row[PROMPT:] for row in me.rows()]
    return [next((n for n, row in enumerate(rows) if word in row), None) for word in words]


class Wrong(list):
    """Goes on after something is wrong, so that one run tells all of it."""

    def tries(self, what, step, *args, **more):
        try:
            return step(*args, **more)
        except Miss as e:
            self.append(f"{what}: {e}")
            print(f"  WRONG  {what}: {e}", flush=True)


def opens(home, me, wrong, words, place, said):
    """Read the session, then open its tab in Rex and check what the client said."""
    wrong.tries(f"{words} opens", me.tap, words)
    wrong.tries(f"{words} opens", me.key, "ctrl+r")
    wrong.tries(f"{words} opens", until, lambda: home.app.front_tab() == place, lambda: f"{home.app.front_tab()} is in front and not {place}")
    wrong.tries(f"{words} opens", home.front, said)


def begin(home, *clients):
    for client in clients:
        home.login(client)
    home.approvals("off")
    home.window = (120, 40)
    home.begin()
    me = home.screen()
    me.size(*home.window)
    me.sees("Describe the work")
    return me, Wrong()


@journey("sessions.by-hand", "sessions.count", "sessions.open", "sessions.reopen", "sessions.rex-untouched", limit=300)
def own_panes(home):
    """A session of each client, in tabs of the person's own. Each ends in its shell, and comes back from the list."""
    sessions = {"claude": ("Books", "Sort the shelves"), "codex": ("Garden", "Weigh the parcels"), "agy": ("Books", "Water the beds")}
    home.plan(**{words: [["work", 3], ["run", "ls shelves", "Look at them first"], ["work", 2], ["say", f"All of it is done, {client}."]]
                 for client, (_, words) in sessions.items()})
    me, wrong = begin(home, *sessions)
    places, first = {}, {}
    for client, (group, words) in sessions.items():
        places[client] = tab(home, group)
        types(home, f"vapor {client}")
        first[client] = until(lambda: next((c for c in home.clients() if c["client"] == client), None), lambda: f"{client} doesn't start: {home.app.text()[-300:]!r}")
        home.say("runs", first[client]["args"], first[client]["account"])
        time.sleep(2)
        me.picture(f"{client}-fresh")
        types(home, words)
        wrong.tries(f"{client} is in the list", until, lambda: None not in listed(me, group, words), lambda: f"{group} and {words} stand at {listed(me, group, words)}")
        me.picture(f"{client}-works")
        wrong.tries(f"{client} asks", me.sees, "ls shelves", "Allow once")
        me.picture(f"{client}-asks")
        home.picture(f"{client}-pane", home.app.text())
        wrong.tries(f"{client} is answered", me.tap, "Allow once")
        wrong.tries(f"{client} goes on", until, lambda: any(r["client"] == client and r["step"] == "say" for r in home.calls("step")), "nothing is said")
        wrong.tries(f"{client} is idle", me.sees, f"{len(places)} idle")
        me.picture(f"{client}-done")
        tree(home)
    order = listed(me, "Sort the shelves", "Weigh the parcels", "Water the beds")
    if None in order or order != sorted(order):
        wrong.append(f"the rows aren't in start order: {order}")
    for n, (client, (_, words)) in enumerate(sessions.items(), 1):
        opens(home, me, wrong, words, places[client], f"All of it is done, {client}.")
        me.key("esc")  # Leave the reader so the grid shows the closed count.
        home.app.show(*places[client])
        types(home, "/exit")
        wrong.tries(f"{client} gives the shell back", ready, home.app)
        home.picture(f"{client}-shell", home.app.text())
        wrong.tries(f"{client} is closed", me.sees, f"{n} closed in the last 7 days")
        me.picture(f"{client}-closed")
    tree(home)
    for n, (client, (_, words)) in zip((3, 2, 1), sessions.items()):
        if listed(me, words) == [None]:
            wrong.tries(f"{client} comes back", me.tap, f"{n} closed")
            wrong.tries(f"{client} comes back", me.sees, words)
        me.picture(f"{client}-under-closed")
        wrong.tries(f"{client} comes back", me.tap, words)
        ran = first[client]
        wrong.tries(f"{client} comes back", until, lambda: any(c["id"] == ran["id"] and c["pid"] != ran["pid"] for c in home.clients()),
                    lambda: f"no new client has the conversation {ran['id']}, but {[(c['client'], c['id']) for c in home.clients()]}")
        wrong.tries(f"{client} comes back", home.front, f"All of it is done, {client}.")
        me.picture(f"{client}-again")
    tree(home)
    home.check(not wrong, f"{len(wrong)} are wrong: {'; '.join(wrong)}")


@journey("sessions.count", "sessions.open", limit=300)
def moved_panes(home):
    """The pane of a session goes to another tab and to another group while the agent works."""
    home.plan(**{"Sort the shelves": [["work", 900]], "Weigh the parcels": [["work", 1], ["say", "They are light."]]})
    me, wrong = begin(home, "claude")
    app = home.app

    def stands(what, group, count, words="Sort the shelves"):
        wrong.tries(what, until, lambda: None not in (at := listed(me, group, words, count)) and at[0] == at[1],
                    lambda: f"{group}, {words}, and {count} stand at {listed(me, group, words, count)}")
        me.picture(what.replace(" ", "-"))
        tree(home)

    books, _ = tab(home, "Books")
    pane = split(home)
    types(home, "vapor claude 'Sort the shelves'")
    stands("in a split", "Books", "1 working")
    _, second = tab(home, "Books")
    app.call("session.move_block", session_id=books, block_id=pane, anchor_block_id=app.front()[1])
    time.sleep(1)
    stands("in another tab", "Books", "1 working")
    garden, _ = tab(home, "Garden")
    app.call("session.transfer_window", session_id=books, window_id=second, to_session_id=garden)
    time.sleep(1)
    stands("in another group", "Garden", "1 working")
    wrong.tries("it opens there", me.tap, "Sort the shelves")
    wrong.tries("it opens there", me.key, "ctrl+r")
    wrong.tries("it opens there", until, lambda: app.front_tab() == (garden, second) and app.pane()["block_id"] == pane,
                lambda: f"{app.front_tab()} {app.front()[1]} is in front and not {(garden, second)} {pane}")
    home.picture("front", app.text())
    me.key("esc")
    home.tell("Sort the shelves", "steps", steps=[["run", "ls shelves", "Look at them first"], ["say", "They are sorted."]])
    wrong.tries("it asks there", me.sees, "ls shelves", "Allow once")
    me.picture("asks")
    wrong.tries("it is answered there", me.tap, "Allow once")
    stands("idle there", "Garden", "1 idle")
    app.show(garden, second)
    types(home, "/exit")
    wrong.tries("it ends there", ready, app)
    types(home, "vapor claude 'Weigh the parcels'")
    stands("the next one there", "Garden", "1 idle", "Weigh the parcels")
    home.check(not wrong, f"{len(wrong)} are wrong: {'; '.join(wrong)}")


@journey("sessions.count", "sessions.open", limit=200)
def second_window(home):
    """A second window of Rex shows another group, and somebody starts a session in it."""
    me, wrong = begin(home, "claude")
    other = window(home, 80, 40)
    place = tab(home, "Garden", other)
    types(home, "vapor claude", other)
    until(home.clients, lambda: f"it doesn't start: {other.text()[-300:]!r}")
    types(home, "Water the beds", other)
    wrong.tries("in the list", until, lambda: None not in listed(me, "Garden", "Water the beds", "1 idle"), lambda: f"{listed(me, 'Garden', 'Water the beds', '1 idle')}")
    me.picture("list")
    opens(home, me, wrong, "Water the beds", place, "Done.")
    home.check(not wrong, f"{len(wrong)} are wrong: {'; '.join(wrong)}")


@journey("sessions.by-hand", "sessions.count", "sessions.open", limit=200)
def another_terminal(home):
    """In a terminal that isn't Rex's, the same commands open in Rex. With `--here` they stay there."""
    home.plan(**{"Sort the shelves": [["work", 1], ["say", "They are sorted."]], "Weigh the parcels": [["work", 1], ["say", "They are light."]]})
    me, wrong = begin(home, "claude")
    app = home.app
    place = tab(home, "Books")
    # An editor that was started from a pane hands Rex's variables to its own terminal, under another name.
    elsewhere = "TERM_PROGRAM=vscode vapor"

    types(home, f"""{elsewhere} claude --append-system-prompt "it's \\$HOME; all" 'Sort the shelves'""")
    first = until(lambda: next(iter(home.clients()), None), lambda: f"it doesn't start: {app.text()[-300:]!r}")
    home.say("runs", first["args"])
    # Vapor puts its own words for the agent below the person's.
    if not any(word.startswith("it's $HOME; all\n") for word in first["args"]):
        wrong.append(f"the client gets other words: {first['args']}")
    wrong.tries("Rex shows it", home.front, "They are sorted.")
    if app.front_tab() == place:
        wrong.append("it runs in the terminal in which it was typed")
    # The grid omits the default group badge. Check the group in Rex itself.
    if not any(group == app.shown and name == "◎ Sessions" for group, name, _ in app.tree()):
        wrong.append("the session is outside the Sessions group")
    wrong.tries("in the list", until, lambda: None not in listed(me, "SESSIONS", "Sort the shelves", "1 idle"),
                lambda: f"{listed(me, 'SESSIONS', 'Sort the shelves', '1 idle')}")
    me.picture("list")
    app.show(*place)
    wrong.tries("one line", until, lambda: "in Rex" in app.text(), lambda: f"the terminal says {app.text()[-300:]!r}")
    wrong.tries("its shell is back", ready, app)
    home.picture("one-line", app.text())

    types(home, elsewhere)
    wrong.tries("Rex shows the screen", home.front, "Describe the work", vapor=True)
    names = [name for _, name, _ in app.tree()]
    home.check(names[:2] == ["♨︎ Vapor", "◎ Sessions"], f"Rex lists the groups as {names}")
    app.show(*place)
    wrong.tries("its shell is back again", ready, app)

    types(home, f"{elsewhere} claude --here 'Weigh the parcels'")
    wrong.tries("it stays here", home.front, "They are light.")
    if app.front_tab() != place:
        wrong.append(f"with --here, {app.front_tab()} is in front and not {place}")
    here = [c["args"] for c in home.clients() if "Weigh the parcels" in " ".join(c["args"])]
    if len(here) != 1 or "--here" in here[0]:
        wrong.append(f"the client gets {here}")
    wrong.tries("outside Rex", until, lambda: "outside rex" in me.text().lower(), "the list doesn't name it")
    me.picture("here")
    tree(home)
    home.check(not wrong, f"{len(wrong)} are wrong: {'; '.join(wrong)}")


@journey("sessions.by-hand", "sessions.open", limit=200)
def rex_is_closed(home):
    """Somebody types a command in a terminal of its own while Rex is closed. Rex's app shows the session as soon as it opens."""
    home.plan(**{"Sort the shelves": [["work", 1], ["say", "They are sorted."]]})
    begin(home, "claude")
    home.app.rex.close()
    if not MAC:  # On a Mac, Vapor starts Rex's app, and this machine has none. There, Rex's server goes on without it.
        home.stop("rex")
    shown = home.x / "logs/terminal.log"
    shell = subprocess.Popen([sys.executable, "-c", "import pty; pty.spawn(['/bin/bash', '-i'])"], env=home.env, cwd=home.root / "work",
                             stdin=subprocess.PIPE, stdout=shown.open("wb"), stderr=subprocess.STDOUT, start_new_session=True)
    home.running["terminal"] = shell
    began = time.monotonic()
    shell.stdin.write(b"vapor claude 'Sort the shelves'\n")
    shell.stdin.flush()
    until(lambda: 'in the group "◎ Sessions". Open Rex to see it.' in home.log("terminal"), lambda: f"the terminal says {home.log('terminal')!r}", 40)
    home.say(f"its line comes after {time.monotonic() - began:.1f} s")
    home.picture("terminal", shown.read_text(errors="replace"))
    home.app = window(home, *home.window[:2])
    until(lambda: home.app.shown, "Rex's app doesn't go to the session")
    home.front("They are sorted.")


@journey("sessions.chapters", limit=200)
def summary(home):
    """Its first chapter names a session that somebody started by hand."""
    home.plan(**{"Fix the upload": [["work", 2], ["say", "The retry starts before the lock is released."]]})
    home.login("claude", models={"sonnet": "claude-sonnet-5-6"})
    me, wrong = begin(home)
    home.act(do="set", to={"summarize-sessions": True}, confirm=True)
    time.sleep(2)  # Vapor leaves out what began before the yes, and it counts in whole seconds.
    tab(home, "Books")
    types(home, "vapor claude")
    until(home.clients, lambda: f"it doesn't start: {home.app.text()[-300:]!r}")
    types(home, "Fix the upload")
    wrong.tries("title", me.sees, "1 idle", "Fix the upload")
    me.picture("title")
    # When the login is taken at that moment, Vapor puts the summary off by a minute. On a busy Mac that happened twice in a row.
    summaries = comes(lambda: home.calls("summary"), 140)
    if not summaries:
        raise Miss("nobody asks Sonnet for a summary")
    wrong.tries("chapter", me.sees, summaries[0]["answer"]["chapter_title"], within=40)
    time.sleep(2)
    me.picture("chapter")
    tree(home)
    home.check(not wrong, f"{len(wrong)} are wrong: {'; '.join(wrong)}")
