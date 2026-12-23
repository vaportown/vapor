# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Every view at every size: the person's own windows, and panes of 80, 60, and 40 columns."""
import re

from home import comes
from journeys import journey

SIZES = (360, 93), (315, 87), (156, 82), (104, 39), (99, 82), (80, 40), (60, 40), (40, 50)
# What opens a view, the words that must be in it at every size, and what goes back besides Esc
VIEWS = {
    "board": (lambda me: me.key("tab"), ("Claude", "Codex", "Antigravity", "Mission", "Effort", "Folder"), ()),
    "names": (lambda me: me.type("Ask @s"), ("Sol", "Sonnet"), ("ctrl+u",)),
    "folder": (lambda me: me.type("Look into ~/"), ("~/",), ("ctrl+u",)),
    "long": (lambda me: me.type("Rename the export button, then look at every place that still says Download. " * 4), ("Rename", "says Download."), ("ctrl+u",)),
    "found": (lambda me: (me.key("ctrl+f"), me.type("keys")), ("keys", "Rotate"), ("esc",)),
    "nothing": (lambda me: (me.key("ctrl+f"), me.type("zzqq")), ("zzqq", "Nothing found"), ("esc",)),
    "login": (lambda me: me.tap("Claude ana"), ("5 hours",), ("esc",)),
}
DAY = {
    "Fix the flaky upload test": [["did", "read", "crates/queue/src/upload.rs"], ["say", "The retry starts before the lock is released."], ["work", 900]],
    "Rotate the signing keys on staging": [["run", "./keys rotate --staging", "Publish the new key"], ["say", "Rotated."]],
    "Name the settings page": [["ask", "What should the settings page be called?", ["Settings", "Preferences"]], ["say", "It has a name."]],
}


def still(me, columns):
    """The words above the usage, without the times and who waits, which go on by themselves.
    Beside the first column stands a preview, and it follows the highlight."""
    rows = [re.sub("(◆.*?)  .*", r"\1", row[:50 if columns >= 104 else columns]) for row in me.tape.read().text().splitlines()]
    above = " ".join(rows).split("Claude ana")[0]
    return re.sub(r"Usage (last )?read.*|\b(\d+(:\d+)?(s|m|h|d|am|pm)|now|in)\b|[◐◓◑◒⠁-⣿▎]|\s", "", above)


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
    me.sees("1 mission active", "Allow once", "3 working", "2 done", "Usage read now", within=40)
    wrong = []
    for size in SIZES:
        me.size(*size)
        me.act("looks")
        rest, at = still(me, size[0]), f"at {size[0]}x{size[1]}"
        me.picture("rest")
        home.check("◆" in me.text(), f"a request has no ◆ {at}", finding=55)
        for name, (open_it, words, more) in VIEWS.items():
            open_it(me)
            if not comes(lambda: all(w in me.text() for w in words), 5):
                wrong.append(f"{name} {at} has no {[w for w in words if w not in me.text()]}")
            me.picture(name)
            me.key("esc", *more)
            if not comes(lambda: still(me, size[0]) == rest, 3):
                wrong.append(f"{name} {at} doesn't go back with Esc")
                me.picture(f"{name}-after")
                me.key("esc", "ctrl+u")
    home.check(not wrong, f"{len(wrong)} are wrong: {'; '.join(wrong)}")
