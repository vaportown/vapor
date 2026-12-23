# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""An installed update takes over a pane without starting its client again."""
import fcntl, json, shutil

from home import comes, until
from journeys import journey


@journey("prompt.start", "sessions.options", "sessions.reopen", limit=390)
def idle_wrapper(home):
    """Update once after the first turn and again after reopening the same conversation."""
    home.login("claude")
    home.approvals("off")
    # Let the wrapper see local installs. Keep background downloads off.
    del home.env["VAPOR_DISABLE_UPDATES"]
    home.env["VAPOR_DISABLE_AUTOUPDATE"] = "1"
    home.env["VAPOR_UPDATE_URL"] = "http://127.0.0.1:9"
    home.begin()
    # Give the build under test a newer version in the installer's directory.
    data = home.root / ".local/share/vapor"
    current = data / "current"
    release = data / "versions/999.0.0"
    release.mkdir(parents=True)
    shutil.copy2(home.bin / "vapor", release / "vapor")
    for helper in home.bin.glob("vapor*"):
        if helper.name != "vapor":
            (release / helper.name).hardlink_to(helper)
    prompt = "Sort the receipts"
    home.plan(**{prompt: [["work", 600]],
                 "Check the totals": [["work", 2], ["run", "make check"], ["say", "Checked."]]})
    me = home.screen()
    task = home.start_session(prompt, "opus", "high")
    first = home.client(prompt)

    def record():
        return json.loads(home.ask(f"/v1/tasks/{task}"))

    def install(before):
        current.symlink_to(release.relative_to(data))
        # Only the wrapper that took over the pane holds this release under the original PID.
        return release / f".running.{before['pid']}"

    def stays(marker, why, seconds):
        home.check(not comes(marker.exists, seconds), f"the wrapper changed {why}")

    def finish_update(client, before, marker):
        # After Ctrl-C the wrapper needs 30 quiet seconds. If the daemon is busy,
        # the next check starts 60 seconds later and still needs time to finish.
        until(marker.exists, f"the idle wrapper didn't take the update ({marker.name})", 30 + 60 + 15)
        home.say("the new release holds", marker.name)
        current.unlink()
        # A second question proves the new wrapper still talks to this daemon and client.
        home.app.type("Check the totals")
        home.app.key("enter")
        me.sees("make check", "Allow once")
        after = record()
        for key in ("id", "pid", "session_id", "rex_block", "title", "account_id"):
            home.check(before[key] == after[key], f"the update changed {key}")
        for key in ("vapor.native_session", "vapor.session_options", "vapor.launched", "vapor.choice"):
            home.check(before["facets"][key] == after["facets"][key], f"the update changed {key}")
        same = home.client(first["id"])
        for key in ("pid", "id", "session", "task", "account", "args"):
            home.check(client[key] == same[key], f"the client changed its {key}")
        with (home.root / ".local/state/vapor/starts" / task).open() as receipt:
            try:
                fcntl.flock(receipt, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pass
            else:
                home.check(False, "another wrapper could claim the running task")
        me.tap("Allow once")
        me.sees("1 done")

    me.sees("1 working")
    marker = install(record())
    # The first check is due after a minute. Once due, it needs three seconds of quiet output.
    stays(marker, "during work", 65)
    home.tell(prompt, "steps", steps=[["run", "make test"], ["say", "Sorted."]])
    me.sees("make test", "Allow once")
    stays(marker, "during a question", 5)
    before = record()
    home.check(before["facets"]["vapor.session_options"]["effort"] == "high", "the wrapper didn't register the chosen effort")
    me.tap("Allow once")
    # To open a pane can change its size, and Vapor presses nothing on a menu that is drawn again.
    until(lambda: home.calls("answered"), "the answer didn't reach the client")
    home.act(do="open", session=task)
    home.front("Sorted.")
    finish_update(first, before, marker)

    home.act(do="open", session=task)
    home.front("Checked.")
    home.app.type("/exit")
    home.app.key("enter")
    me.sees("1 closed")
    home.act(do="open", session=task)
    home.front("Checked.")
    home.app.type("unfinished draft")
    home.front("unfinished draft")
    again = home.client(first["id"])
    home.check(again["pid"] != first["pid"], "the client never reopened")
    before = record()
    marker = install(before)
    stays(marker, "with a draft", 65)
    home.app.key("c", "ctrl")
    home.front("Checked.")
    finish_update(again, before, marker)
    prompts = [r["prompt"] for r in home.calls("prompt") if r["conversation"] == first["id"]]
    home.check(prompts == [prompt, "Check the totals", "Check the totals"], "a turn was lost or repeated")
