# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Every view at every size: the person's own windows, and panes of 80, 60, and 40 columns."""
import re

from home import comes
from journeys import journey

SIZES = (360, 93), (315, 87), (156, 82), (104, 39), (99, 82), (80, 40), (60, 40), (40, 50)
# What opens a view, the words that must be in it at every size, and what goes back besides Esc
VIEWS = {
    "models": (lambda me: me.key("tab"), ("MODELS", "Claude", "Codex", "Mission", "EFFORT"), ()),
    "names": (lambda me: me.type("Ask @s"), ("@ PICK", "@sol", "@sonnet"), ("ctrl+u",)),
    "folder": (lambda me: me.type("Look into ~/"), ("~/",), ("ctrl+u",)),
    "long": (lambda me: me.type("Rename the export button, then look at every place that still says Download. " * 4), ("Rename", "says Download."), ("ctrl+u",)),
    "found": (lambda me: (me.key("ctrl+f"), me.type("keys")), ("keys", "Rotate"), ("esc",)),
    "nothing": (lambda me: (me.key("ctrl+f"), me.type("zzqq")), ("zzqq", "nothing found"), ("esc",)),
    "login": (lambda me: me.tap(first_login(me)), ("5 hours", "Hold…"), ("esc",)),
    "settings": (lambda me: me.tap("Settings", row=-1, cols=52), ("Model quality", "Renew sign-ins", "close"), ("esc",)),
}
DAY = {
    "Fix the flaky upload test": [["did", "read", "crates/queue/src/upload.rs"], ["say", "The retry starts before the lock is released."], ["work", 900]],
    "Rotate the signing keys on staging": [["run", "./keys rotate --staging", "Publish the new key"], ["say", "Rotated."]],
    "Name the settings page": [["ask", "What should the settings page be called?", ["Settings", "Preferences"]], ["say", "It has a name."]],
}


def first_login(me):
    """The start of its row. The client has its whole name only where the row has room for it."""
    return "Claude ana" if "Claude ana" in me.text() else "Cld ana"


def first(columns):
    """The cells of the first column that every pane has, whatever stands beside it."""
    return 54 if columns >= 92 else columns


def still(me, columns):
    """The words above the usage, without what goes on by itself: the times, who waits, the
    release that the daemon finds out, when the mission in the folder “work” goes on, what it used
    and says, and how much of its name fits beside that time. Beside the first column stands a
    preview, and it follows the highlight."""
    rows = [re.sub(r"^ +wor\b.*|(?<=Keep the test).*", "", row[:first(columns)]) for row in me.rows()]
    above = re.split("USAGE|Claude ana|Cld ana", " ".join(rows))[0]
    return re.sub(r"Usage (last )?read.*|\b(\d+(:\d+)?(s|m|h|d|am|pm|a|p|f| fuel)|now|in|waiting)\b|(?<=Opus )[\d.]+|[◐◓◑◒⠁-⣿▎▸❯─━▕]|\s", "", above)


@journey("screen.widths", "screen.rows", "screen.tap", limit=420)
def all_sizes(home):
    for client in ("claude", "codex", "agy"):
        home.login(client)
    home.approvals("off")
    home.begin()
    home.plan(**DAY)
    me = home.screen()
    for prompt, model in (("Compare the two map libraries", "neon"), ("Draft the release notes", "sonnet"), *zip(DAY, ("opus", "sol", "opus"))):
        home.start_session(prompt, model)
    home.act(do="start", key="views", prompt="Keep the test suite green", choice={"target": "mission", "folder": str(home.root / "work")})
    me.sees("1 active", "NEEDS YOU · 2", "3 working", "2 done", "59%", within=40)
    wrong = []
    for size in SIZES:
        me.size(*size)
        me.act("looks")
        rest, at = still(me, size[0]), f"at {size[0]}x{size[1]}"
        me.picture("rest")
        home.check("NEEDS YOU · 2" in me.text(), f"no heading counts the request {at}")
        missions = me.text(first(size[0])).partition("MISSIONS")[2].partition("USAGE")[0]
        home.check("Keep the test" in missions, f"the mission has no row {at}")
        for name, (open_it, words, more) in VIEWS.items():
            open_it(me)
            if not comes(lambda: all(w in me.text() for w in words), 5):
                wrong.append(f"{name} {at} has no {[w for w in words if w not in me.text()]}")
            me.picture(name)
            me.key("esc", *more)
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
    home.start_session("Clean the build", "opus")
    me.key("ctrl+f")
    me.sees("Find in titles", "NEEDS YOU · 1", "Allow once")
    me.picture("request")
    first = next(n for n, row in enumerate(me.rows()) if "Clean the build" in row)
    above = me.rows()[first - 1].strip()
    home.check(not above or "NEEDS YOU" in above, f"right above the request stands {above}")
