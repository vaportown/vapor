# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""An installed update takes over a pane without starting its client again."""
import fcntl, json

from home import comes, until
from journeys import journey


@journey("prompt.start", "sessions.options", "sessions.reopen", limit=150)
def idle_wrapper(home):
    """Update once after the first turn and again after reopening the same conversation."""
    home.login("claude")
    home.approvals("off")
    release = home.x / "release"
    moved = home.x / "moved"
    home.env["VAPOR_HANDOVER_PROGRAM"] = str(release)
    home.begin()
    prompt = "Sort the receipts"
    home.plan(**{prompt: [["work", 600]],
                 "Check the totals": [["work", 2], ["run", "make check"], ["say", "Checked."]]})
    me = home.screen()
    task = home.start_session(prompt, "opus", "high")
    first = home.client(prompt)

    def record():
        return json.loads(home.ask(f"/v1/tasks/{task}"))

    def install():
        # Only the exec of the new wrapper leaves a mark. Use the real program for both calls.
        new = home.x / "install"
        new.write_text('''#!/bin/sh
if [ "$1" != __handover-check ]; then echo $$ > "$HOME/.trial/moved"; fi
exec "$HOME/.local/bin/vapor" "$@"
''')
        new.chmod(0o755)
        new.rename(release)

    def stays(why):
        home.check(not comes(moved.exists, 2), f"the wrapper changed {why}")

    def finish_update(client, before):
        until(lambda: moved.exists() and moved.read_text().strip() == str(before["pid"]),
              "the idle wrapper didn't take the update", 30)
        release.unlink()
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
        moved.unlink()

    me.sees("1 working")
    install()
    stays("during work")
    home.tell(prompt, "steps", steps=[["run", "make test"], ["say", "Sorted."]])
    me.sees("make test", "Allow once")
    stays("during a question")
    before = record()
    home.check(before["facets"]["vapor.session_options"]["effort"] == "high", "the wrapper didn't register the chosen effort")
    me.tap("Allow once")
    home.act(do="open", session=task)
    home.front("Sorted.")
    finish_update(first, before)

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
    install()
    stays("with a draft")
    home.app.key("c", "ctrl")
    home.front("Checked.")
    finish_update(again, before)
    prompts = [r["prompt"] for r in home.calls("prompt") if r["conversation"] == first["id"]]
    home.check(prompts == [prompt, "Check the totals", "Check the totals"], "a turn was lost or repeated")
