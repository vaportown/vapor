# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Read an earlier reply and review a changed decision through a private Rex session."""
import base64
import json
import random
import re
import struct
import zlib

from home import until
from journeys import journey
from journeys.answers import said


def resized(screen, cols, rows):
    """The terminal copies old rows on a resize. Wait for Vapor to paint the new layout."""
    frame = screen.tape.read()
    if (frame.cols, frame.rows) != (cols, rows):
        shown = frame.shots
        screen.size(cols, rows)
        until(lambda: screen.tape.read().shots > shown, "Home did not redraw after a resize")
    screen.act(f"inspects the {cols}-column screen")


@journey("sessions.open", "queue.first", limit=120, new=True)
def earlier_reply(home):
    """Two replies from the same conversation stay separate while another session needs an answer."""
    home.login("claude")
    home.begin()
    home.plan(**{
        "Check the retry": [["say", "Retry failed at 32 MB."]],
        "Check the quota": [["say", "Quota passed."]],
        "Plan a release": [["ask", "Which day?", ["Monday", "Friday"]]],
    })
    me = home.screen()
    me.sees("Describe the work")
    session = home.start_session("Check the retry", "opus")
    home.act(do="open", session=session)
    home.front("Retry failed at 32 MB.")
    home.app.type("Check the quota")
    home.app.key("enter")
    home.front("Quota passed.")
    home.start_session("Plan a release", "opus")
    me.sees("Which day?")
    me.key("f6")
    me.sees("2 unread", "Retry failed", "Quota passed", "Needs you 1")
    for width in (40, 60, 80, 140):
        resized(me, width, 28)
        me.sees("Check the retry", "Retry failed", "Check the quota", "Quota passed")
        me.picture("replies")
    me.tap("Quota passed")
    me.sees("Mark unread", "Quota passed")
    me.key("esc", "u")
    me.sees("Retry failed", "1 unread")
    me.misses("Quota passed")
    me.tap("Retry failed")
    me.sees("Mark unread", "Retry failed at 32 MB.")
    me.key("m")
    me.sees("Mark read")
    me.key("esc", "esc", "f6")
    me.sees("1 unread", "Retry failed", "Quota passed")
    home.check(not home.calls("program ended"), "reading a reply answered the other session")
    me.tap("Needs you")
    me.sees("Which day?")
    me.tap("Friday")
    home.check("Friday" in said(home)[0], "the pending question lost its answer")


def chart(file, bar):
    """Two bars on a textured background so the PNG spans several Kitty commands."""
    shade = random.Random(8)

    def chunk(name, data):
        return struct.pack(">I", len(data)) + name + data + struct.pack(">I", zlib.crc32(name + data))

    def pixel(x, y):
        if 10 <= x < 160 and 12 <= y < 28:
            return b"\x34\xae\xac"
        if 10 <= x < bar and 36 <= y < 52:
            return b"\x64\x82\xd2"
        return bytes((0x15, 0x21, shade.randrange(0x2b, 0x3b)))

    pixels = b"".join(b"\0" + b"".join(pixel(x, y) for x in range(200)) for y in range(64))
    file.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", 200, 64, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b""))


def charts(screen):
    """Distinct chart contents placed in the terminal output, independent of image ID."""
    frame = screen.tape.read()
    return {png for i, _ in frame.placed if i in frame.images and frame.images[i]["a"].get("f") == "100"
            and (png := base64.b64decode(frame.images[i]["frames"][0]))[16:24] == struct.pack(">II", 200, 64)}


@journey("queue.person-answers", "queue.show-all", "queue.answer-once", limit=120, new=True)
def compare(home):
    """Inspect both images, request another case, then choose on the revised evidence."""
    home.login("claude")
    home.begin()
    for name, bar in [("before", 62), ("after", 142), ("wide", 179)]:
        chart(home.root / "work" / f"{name}.png", bar)
    ask = ("vapor ask --decision --key bars 'Which range?' --choice Short --choice Long "
           "--recommend Long --consequence 'Includes the slowest day.' --before before.png --after ")
    home.plan(**{"Choose a range": [["shell", ask + "after.png"], ["shell", ask + "wide.png"], ["say", "Chart updated."]]})
    me = home.screen()
    me.sees("Describe the work")
    session = home.start_session("Choose a range", "opus")
    me.sees("Which range?", "Compare", "Request info", "Revision")
    me.tap("Compare")
    # A click sent to the old row during a resize must be dropped. Wait
    # for the transition before starting the resize part of this journey.
    me.sees("Before", "Both", "After", "200×64")
    for width in (40, 80, 140):
        resized(me, width, 36)
        me.sees("Before", "Both", "After", "200×64")
        until(lambda: len(charts(me)) == 2, "Rex did not get both comparison images")
        me.picture("pair")
    original = charts(me)
    home.check(all(len(png) > 3072 for png in original), "a chart fit in one 4096-byte base64 chunk")
    me.key("right")
    until(lambda: len(charts(me)) == 1, "the solo view did not remove the other image")
    replaced = charts(me)
    home.check(replaced < original, "After was not one of the two original charts")
    me.key("esc")
    me.sees("Request info")
    until(lambda: not charts(me), "a chart stayed over the choices")
    me.tap("Request info")
    me.sees("Send question")
    me.type("Show the widest day")
    # A draft of an answer below the client must not replace a different
    # question being written about the evidence in Home.
    home.act(do="open", session=session)
    home.front("Ctrl+Q answer")
    home.app.key("q", "ctrl")
    home.front("Esc back")
    home.app.type("Try a line")
    home.front("Try a line")
    me.key("esc")
    me.sees("Compare", "Request info", "Edit draft…")
    me.misses("Try a line")
    me.tap("Request info")
    me.sees("Send question", "Show the widest day")
    me.key("enter")
    first = json.loads(said(home)[0])
    home.check(home.calls("program ended")[0]["code"] == 6 and first.get("info_requested")
               and first["text"] == "Show the widest day" and not first.get("resolution"),
               "a request for more evidence became a decision")
    me.sees("Request info", "Compare", "2. Long")
    me.tap("Compare")
    until(lambda: len(charts(me)) == 2, "Rex did not get the revised comparison")
    home.check(charts(me) & original == original - replaced, "Rex replaced the wrong chart or kept the old revision")
    me.picture("revision")
    me.key("esc")
    me.tap("2. Long")
    second = json.loads(said(home, 2)[1])
    home.check(home.calls("program ended")[1]["code"] == 0 and first["id"] != second["id"]
               and "Long" in json.dumps(second["resolution"]), "the choice did not reach its own revision")


@journey("queue.first", "queue.person-answers", limit=120, new=True)
def alerts(home):
    """Compare Home's alert counts with the messages the terminal received for 32 ordinary questions."""
    home.login("claude")
    home.begin()
    # Spread questions across the daemon's updates. The machine decides how many
    # arrive in one update. The fixed arrivals in alert_tradeoff test the interval.
    (home.root / "work" / "questions.py").write_text("""import json
import subprocess
import time

ids = set()
start = int(time.time()) + 1
for batch in range(8):
    for part, offset in enumerate((.070, .226, .384, .652)):
        time.sleep(max(0, start + batch + offset - time.time()))
        key = f'entry-{batch}-{part}'
        result = subprocess.check_output(['vapor', 'ask', '--no-wait', '--key', key, 'Question ' + key + '?'])
        ids.add(json.loads(result)['id'])
assert len(ids) == 32
""")
    home.plan(**{"Submit forms": [["shell", "python3 questions.py"], ["say", "Questions submitted."]]})
    me = home.screen()
    me.sees("Describe the work")
    resized(me, 150, 85)
    home.start_session("Submit forms", "opus")
    result = until(lambda: home.calls("program ended"), "questions never finished", 40)[0]
    home.check(result["code"] == 0, "a question failed or shared an ID")
    me.sees("Question entry-0-0?", "UP NEXT · 31")
    me.picture("all-questions")
    me.key("?")
    me.sees("Rex alerts in this window")
    me.picture("alert-summary")
    counts = re.search(r"(\d+) sent · (\d+) without filtering · (\d+) grouped", me.text())
    home.check(counts, "missing alert counts")
    sent, baseline, grouped = map(int, counts.groups())
    received = me.tape.read().needs_alerts
    home.say("Alerts", sent, "without grouping", baseline, "grouped", grouped, "received", received)
    home.check(0 < sent <= baseline <= 32 and sent + grouped == baseline and sent == received,
               "the alert counts differ from what the terminal received")
    me.key("esc")
    me.sees("Question entry-0-0?", "UP NEXT · 31")
