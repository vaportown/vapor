# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The update from 0.7.85, the way back, and what can go wrong on the way."""
from journeys import journey
from update import Person


@journey("sessions.count", limit=290)
def sessions_go_on(home):
    """Sessions that work, wait, and are idle go on through the update, the way back, and a second update."""
    home.approvals("off")
    home.plan(**{
        "Write the text": [["work", 60, "Writing"], ["say", "Here is the text."], ["wait"]],
        "Clean up": [["run", "rm -rf build", "Remove the old build"], ["work", 1], ["say", "Cleaned."], ["wait"]],
        "Say hello": [["say", "Hello."], ["wait"]]})
    me = Person(home)
    writer = me.session("writer", "Write the text")
    asks = me.session("asks", "Clean up")
    idle = [me.session(client, "Say hello", client) for client in ("codex", "agy")]
    every = [writer, asks, *idle]
    me.has(*every)
    screen = me.update()
    me.has(*every)
    screen.sees("rm -rf build", "Allow once")
    screen.picture("updated")
    screen.tap("Allow once")
    asks.tab.sees("Cleaned.")
    me.moved(*idle)
    me.has(*every)
    screen.key("q")
    me.go_back()
    me.has(*every)
    me.update().picture("updated-again")
    me.has(*every)
    me.over(*every)
