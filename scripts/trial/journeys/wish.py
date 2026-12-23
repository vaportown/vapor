# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""A session keeps what the person chose: the model, the level, Ultra, and the permission mode."""
import json, re, sqlite3

from home import choice, until
from journeys import journey
from journeys.limits import moved


def runs(client):
    """What a client was started with, and what it may do: the family of the model, the level, the switch for Ultra, and the mode.
    Until a login has listed its models, Claude Code gets the name of the family."""
    model, level = choice(client["args"])
    switch = re.search(r'"ultracode":\s*(true|false)', " ".join(client["args"]))
    may = client["may"]
    if isinstance(may, dict):
        may = f"{may['active_permission_profile']['id']} {may['approvals_reviewer']}"
    return (next((name for name in ("opus", "astra") if name in str(model)), model), level, switch and f"ultracode {switch[1]}", may)


def on_record(home):
    """What Vapor's record has as the person's choice."""
    with sqlite3.connect(home.root / ".local/share/vapor/vapor.db") as db:
        return next((json.loads(facets).get("vapor.choice", {}) for facets, in db.execute("SELECT facets_json FROM core_tasks")), {})


@journey("limit.other-client", "sessions.options", "sessions.reopen", limit=300, new=True)
def there_and_back(home):
    """Opus runs at max with Ultra in auto mode. At its limit the session goes on in Codex. The person sets another level there, closes the
    session, and opens it again. When Codex is used up, the session comes home to Claude, which has room again."""
    wrong = []

    def shows(when, client, *expected):
        home.say(f"{when}:", client["client"], *runs(client))
        home.picture(when.replace(" ", "-"), "\n".join(client["args"]))
        if runs(client) != expected:
            wrong.append(f"{when} it runs {runs(client)}, and not {expected}")

    home.set("modes", True)
    home.login("claude")
    home.login("codex")
    home.begin()
    home.plan(**{"Fix the upload": [["work", 2], ["say", "Step 1 is done."], ["work", 1], ["limit", "five", 7200]],
                 "ontinu": [["work", 2], ["say", "Step 2 is done."]], "Go on": [["work", 2], ["limit", "five", 7200]]})
    me = home.screen()
    home.start_session("Fix the upload", "opus", "max", ultra=True)
    first = home.client("Fix the upload")
    shows("at the start", first, "opus", "max", "ultracode true", "auto")
    second = moved(home, first, "codex")
    shows("after the limit", second, "astra", "ultra", None, ":workspace auto_review")
    me.sees("1 done", within=40)
    me.picture("in-codex")
    home.tell(second["pid"], "pick", level="high")
    until(lambda: on_record(home).get("effort") == "high", lambda: f"after the pick Vapor has {on_record(home)} on record")
    home.say("on record:", on_record(home))
    me.tap("Fix the upload")
    home.front("Step 2 is done.")
    home.app.type("/exit")
    home.app.key("enter")
    me.sees("1 closed")
    me.tap("1 closed")
    me.sees("closed · all", "Fix the upload")
    me.picture("closed")
    me.tap("Fix the upload")
    third = until(lambda: next((c for c in home.clients() if c["pid"] != second["pid"]), None), "it doesn't come back", 30)
    home.check(third["id"] == second["id"], f"it comes back with {third['id']}, and {second['id']} was closed")
    shows("opened again", third, "astra", "high", None, ":workspace auto_review")
    home.front("Step 2 is done.")
    home.meter("claude", five=5, five_resets=4, week=7)
    home.act(do="login", id="claude:ana-example", act="read_again")
    me.sees("93%")
    home.front("Step 2 is done.")
    home.app.type("Go on")
    home.app.key("enter")
    last = moved(home, third, "claude")
    shows("at home", last, "opus", "high", "ultracode false", "auto")
    me.sees("1 done", within=40)
    me.picture("at-home")
    home.check(not wrong, ". ".join(wrong))
