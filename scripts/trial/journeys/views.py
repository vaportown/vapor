# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Every view at every size: the person's own windows, and panes of 80, 60, and 40 columns."""
import re

from home import comes
from journeys import journey

SIZES = (360, 93), (315, 87), (156, 82), (104, 39), (99, 82), (80, 40), (60, 40), (40, 50)


def open_login(me):
    """The provider can be an icon. Tap the first ana row under Usage."""
    rows = [row[:52] for row in me.rows()]
    heading = next(i for i, row in enumerate(rows) if "USAGE" in row)
    # The prompt can name ana even when the login rows are folded.
    if not any("Login" in line for line in rows[heading + 1:]):
        me.tap("USAGE", cols=52)
        me.sees("Login")
        rows = [row[:52] for row in me.rows()]
        heading = next(i for i, row in enumerate(rows) if "USAGE" in row)
    me.tap("ana", row=sum("ana" in line for line in rows[:heading]), cols=52)


def open_settings(me):
    me.tap("Settings", row=-1, cols=52)
    me.sees("New sessions", "close")
    if "Renew sign-ins" not in me.text():
        me.key("end")


# What opens a view, the words that must be in it at every size, and what goes back besides Esc
VIEWS = {
    "models": (lambda me: me.key("tab"), ("MODELS", "Opus", "Sol", "Mission", "EFFORT"), ()),
    "names": (lambda me: me.type("Ask @s"), ("@ PICK", "@sol", "@sonnet"), ("ctrl+u",)),
    "folder": (lambda me: me.type("Look into ~/"), ("~/",), ("ctrl+u",)),
    "long": (lambda me: me.type("Rename the export button, then look at every place that still says Download. " * 4), ("Rename", "says Download."), ("ctrl+u",)),
    "found": (lambda me: (me.key("ctrl+f"), me.type("keys")), ("keys", "Rotate"), ("esc", "esc")),
    "nothing": (lambda me: (me.key("ctrl+f"), me.type("zzqq")), ("zzqq", "nothing found"), ("esc", "esc")),
    "login": (open_login, ("5 hours", "Read again"), ("esc",)),
    "settings": (open_settings, ("Renew sign-ins", "close"), ("esc",)),
}
DAY = {
    "Fix the flaky upload test": [["did", "read", "crates/queue/src/upload.rs"], ["say", "The retry starts before the lock is released."], ["work", 900]],
    "Rotate the signing keys on staging": [["run", "./keys rotate --staging", "Publish the new key"], ["say", "Rotated."]],
    "Name the settings page": [["ask", "What should the settings page be called?", ["Settings", "Preferences"]], ["say", "It has a name."]],
}


def first(columns):
    """The cells of the first column that every pane has, whatever stands beside it."""
    return 54 if columns >= 92 else columns


def still(me, columns):
    """The words above the usage, without what goes on by itself: the times, who waits, the
    release that the daemon finds out, when the mission in the folder “work” goes on, what it used
    and says, and how much of its name fits beside that time. Beside the first column stands a
    preview, and it follows the highlight."""
    rows = [re.sub(r"^ +wor\b.*|(?<=Keep the test).*|^ +(?:any model|Nothing to do right now\.)", "", row[:first(columns)]) for row in me.rows()]
    above = " ".join(rows).partition("USAGE")[0]
    return re.sub(r"Usage (last )?read.*|\b(\d+(:\d+)?(s|m|h|d|am|pm|a|p|f| fuel)|now|in|waiting)\b|(?<=Opus )[\d.]+|[◐◓◑◒⠁-⣿▎▸❯─━▕]|\s", "", above)


@journey("screen.widths", "screen.rows", "screen.tap", limit=420)
def all_sizes(home):
    for client in ("claude", "codex", "agy"):
        home.login(client)
    home.approvals("off")
    home.begin()
    home.plan(**DAY)
    me = home.screen()
    home.wait_for_logins(3)
    for prompt, model in (("Compare the two map libraries", "neon"), ("Draft the release notes", "sonnet"), *zip(DAY, ("opus", "sol", "opus"))):
        home.start_session(prompt, model)
    home.act(do="start", key="views", prompt="Keep the test suite green", choice={"target": "mission", "folder": str(home.root / "work")})
    me.sees("1 active", "NEEDS YOU · 2", "1 work", "2 idle", "59%", within=40)
    # The first-run guide takes the mission row at 104 columns.
    if "Turn on Remote Control in Rex" in me.text(52):
        me.tap("Not now", cols=52)
        me.misses("Not now", cols=52)
        me.key("esc")
    wrong = []
    for size in SIZES:
        me.size(*size)
        me.act("looks")
        rest, at = still(me, size[0]), f"at {size[0]}x{size[1]}"
        me.picture("rest")
        home.check("NEEDS YOU · 2" in me.text(), f"no heading counts the request {at}")
        phone = size[0] == 40
        if phone:
            me.tap("Missions", row=-1)
            me.sees("MISSIONS", "Keep the test")
        # Follow the heading when the grid moves to the right of the prompt.
        rows = me.rows()
        start = next((row.index("MISSIONS") for row in rows if "MISSIONS" in row), 0)
        grid = " ".join(row[max(0, start - 6):] for row in rows)
        missions = grid.partition("MISSIONS")[2].partition("USAGE")[0]
        home.check("Keep the test" in missions, f"the mission has no row {at}")
        if phone:
            me.tap("Sessions", row=-1)
            me.key("esc")
        for name, (open_it, words, more) in VIEWS.items():
            usage = phone and name in ("login", "settings")
            if usage:
                me.tap("Usage", row=-1)
                me.sees("USAGE", "Settings")
            open_it(me)
            if not comes(lambda: all(w in me.text() for w in words), 5):
                wrong.append(f"{name} {at} has no {[w for w in words if w not in me.text()]}")
            me.picture(name)
            me.key("esc", *more)
            if usage:
                me.tap("Sessions", row=-1)
                me.key("esc")
            if not comes(lambda: still(me, size[0]) == rest, 15):  # A busy Mac needed 8 s to take in the long prompt.
                wrong.append(f"{name} {at} doesn't go back with Esc")
                me.picture(f"{name}-after")
                me.key("esc", "ctrl+u")
    home.check(not wrong, f"{len(wrong)} are wrong: {'; '.join(wrong)}")


@journey("screen.rows", limit=60)
def small_pane(home):
    """A request comes while the list of sessions is open in a pane of 20 rows."""
    home.login("claude")
    home.approvals("off")
    home.begin()
    home.plan(**{"Clean the build": [["work", 3], ["run", "rm -rf build", "Start from nothing"], ["say", "Clean."]]})
    me = home.screen()
    me.size(60, 20)
    home.wait_for_logins(1)
    home.start_session("Clean the build", "opus")
    me.key("ctrl+f")
    me.sees("Find in titles", "1 needs you", "Clean the build", "Run rm -rf build")
    me.picture("pending")
    me.tap("! 1 needs you", row=-1)
    me.sees("NEEDS YOU · 1", "Allow once", "Clean the build")
    me.picture("request")
    first = next(n for n, row in enumerate(me.rows()) if "Clean the build" in row)
    above = me.rows()[first - 1].strip()
    home.check(not above or "NEEDS YOU" in above, f"right above the request stands {above}")
