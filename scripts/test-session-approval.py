#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise Vapor Approve with a real local host and wrapper in a disposable HOME.

Use python3 scripts/test-session-approval.py target/debug after building vapor and vapord.
The normal journey uses a private Unix socket. The optional Linux --person-cli flag also
exercises the installed CLI spelling inside an explicitly isolated loopback-only namespace.
"""

import argparse
import ast
import base64
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tarfile
import tempfile
import time

# The other real wrapper journey owns the shared Unix connection, private process teardown
# and network-namespace guard. Loading it as a module does not start either fixture.
helpers = runpy.run_path(str(Path(__file__).with_name("test-selection-disclosure.py")))
UnixHost = helpers["UnixHost"]
process = helpers["process"]
wait_for = helpers["wait_for"]

CHILD = """
import hashlib, json, os, select, subprocess, sys, time, tty
from pathlib import Path
home = Path(os.environ["HOME"])
if not os.isatty(0) or any(a in ["-p", "--print", "--version", "auth"] for a in sys.argv[1:]):
    sys.exit(1)
tty.setraw(0)
state = None

def cli(*args, env=None):
    return subprocess.check_output([os.environ["FIXTURE_CLI"], *args], stdin=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL, env=env, timeout=5)

def refused(env, *args):
    try:
        cli("files", *(args or ["ls"]), env=env)
    except subprocess.CalledProcessError:
        return True
    return False

if os.environ.get("FIXTURE_IDLE"):
    # No screen or title changes to cause a second lifecycle report.
    assert "VAPOR_SESSION_TOKEN" not in os.environ and "VAPOR_SESSION_CREDENTIAL" not in os.environ
    assert refused(os.environ)
    (home / "idle-waiting").touch()
    while not (home / "idle-restored").is_file():
        time.sleep(.02)
    for phase in ["authorized", "renewed"]:
        if phase == "renewed":
            while not (home / "idle-restarted").is_file():
                time.sleep(.05)
        while refused(os.environ):
            time.sleep(.25)
        # spec[verify summary.turn.automatic] spec[verify helper.vendor-setting]
        # The wrapper link also renews the check after a host restart.
        args = ["history", "auto-summaries"]
        check = json.loads(cli(*args, "check"))
        assert check == {"gate": "off" if phase == "authorized" else "enabled", "last_check": "unknown"}
        for options in [["status"], ["models"], ["off"], ["check", "another-session"]]:
            denied = subprocess.run([os.environ["FIXTURE_CLI"], *args, *options],
                                    stdin=subprocess.DEVNULL, capture_output=True, timeout=5)
            assert denied.returncode and not denied.stdout
        # This session knows the original file's ID. It was never granted a copy.
        assert refused(os.environ, "cat", (home / "file-id").read_text())
        assert refused(os.environ, "meta", (home / "file-id").read_text())
        (home / ("idle-" + phase)).touch()
    while not (home / "idle-exit").is_file():
        time.sleep(.05)
    sys.exit(0)

(home / "child-started").touch()
while True:
    # Request a decision without sending any keystrokes to this PTY.
    if (home / "ask-permission").exists():
        case = (home / "ask-permission").read_text()
        (home / "ask-permission").unlink()
        env = {k:v for k,v in os.environ.items()
               if k not in ("VAPOR_SESSION_CREDENTIAL", "VAPOR_SESSION_TOKEN")}
        if case == "unbound":
            env["VAPOR_SESSION_ID"] = "other"
        if case == "wrong-task":
            env["VAPOR_TASK_ID"] = "other"
        cmd = [env["FIXTURE_CLI"], "ask", "--permission", "Write fixture.txt?",
               "--wait", "1" if case == "expire" else "15"]
        if case == "interrupted":
            asking = subprocess.Popen(cmd, env=env, stdin=subprocess.DEVNULL,
                                      stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            until = time.monotonic() + 10
            while not (home / "interrupt-ask").is_file() and time.monotonic() < until:
                time.sleep(.02)
            asking.terminate()
            output, _ = asking.communicate(timeout=5)
            result = [asking.returncode, output.decode()]
        else:
            answer = subprocess.run(cmd, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
            result = [answer.returncode, answer.stdout.decode()]
        out = home / "decision.tmp"
        out.write_text(json.dumps(result))
        out.rename(home / ("decision-" + case))
    if (home / "check-files").is_file():
        (home / "check-files").unlink()
        # spec[verify files.agents.scoped-access] spec[verify forum.compat.v1-routes]
        try:
            post = (home / "post").read_text()
            assert b"Fixture delivery" in cli("forum", "show", "post/" + post, "--json")
            file = home / "result.md"
            file.write_text("Fixture result")
            stored = cli("files", "add", file).decode().strip()
            assert cli("files", "cat", stored) == file.read_bytes()
            # A shell can filter both launch credential names. Its own link
            # works only for this session, and never overrides a blank value.
            filtered = {k: v for k, v in os.environ.items()
                        if k not in ("VAPOR_SESSION_TOKEN", "VAPOR_SESSION_CREDENTIAL")}
            assert cli("files", "cat", stored, env=filtered) == file.read_bytes()
            assert json.loads(cli("files", "meta", stored, env=filtered)) == {
                "id": stored, "name": file.name, "bytes": file.stat().st_size,
                "mime":"text/markdown", "sha256":hashlib.sha256(file.read_bytes()).hexdigest()}
            catalog = json.loads(cli("files", "ls", "--json", env=filtered))
            assert catalog == {"files":[json.loads(cli("files", "meta", stored, env=filtered))], "next_cursor":None}
            assert json.loads(cli("files", "ls", "--json", "--after", stored, env=filtered))["files"] == []
            tab = json.loads(cli("panel", "read", env=filtered))
            assert tab["id"] == (home / "enrolled-id").read_text() and tab["kind"] == "session"
            subject = {k:tab[k] for k in ["host_id","kind","id"]}
            saved = json.loads(subprocess.check_output(
                [os.environ["FIXTURE_CLI"], "links", "save", "--json-stdin"],
                env=filtered, input=json.dumps({"subject":subject, "url":"https://example.org/article",
                "title":"Fixture", "format":"article", "markdown":"Fixture reading."}).encode(),
                stderr=subprocess.DEVNULL, timeout=5))
            assert not saved["kept"] and saved["markdown"] == "Fixture reading."
            for action, body in [("list", {"subject":subject}), ("library", {"host_id":subject["host_id"]})]:
                denied = subprocess.run(
                    [os.environ["FIXTURE_CLI"], "notes", action, "--json-stdin"],
                    env=filtered, input=json.dumps(body).encode(),
                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=5)
                assert denied.returncode and not denied.stdout
            assert refused(dict(filtered, VAPOR_SESSION_ID="different"))
            assert refused(dict(filtered, VAPOR_SESSION_CREDENTIAL=""))
            assert refused(dict(filtered, VAPOR_SESSION_LINK_CREDENTIAL="invalid"))
            png = home / "point.png"
            (home / "image-id").write_text(cli("files", "add", png).decode().strip())
            (home / "file-id").write_text(stored)
        except (AssertionError, subprocess.SubprocessError, OSError):
            (home / "files-failed").write_text("fixture assertion at " + str(sys.exc_info()[2].tb_lineno))
        else:
            (home / "files-ok").touch()
    if (home / "recheck-files").exists():
        (home / "recheck-files").unlink()
        try:
            post = (home / "post").read_text()
            assert b"Fixture delivery" in cli("forum", "show", "post/" + post, "--json")
            assert cli("files", "cat", (home / "file-id").read_text()) == b"Fixture result"
            assert json.loads(cli("panel", "read"))["id"] == (home / "enrolled-id").read_text()
        except (AssertionError, subprocess.SubprocessError, OSError):
            (home / "recheck-failed").touch()
        else:
            (home / "recheck-ok").touch()
    wanted = (home / "show").read_text()
    if wanted != state:
        state = wanted
        os.write(1, (home / state).read_bytes())
        (home / "drawn").write_text(state)
    if select.select([0], [], [], .03)[0]:
        data = os.read(0, 1024)
        if not data:
            break
        with (home / "input").open("ab") as captured:
            captured.write(data)
"""


# The terminal and its single-use reviewer share this fixture. The command is
# display text. Only the wrapper can send keys, and only the child records them.
CODEX = r"""
import json, os, select, sys, time, tty
from pathlib import Path

root = Path(__file__).resolve().parents[1] / "delivery"
def record(event):
    with (root / "events").open("a") as log:
        log.write(f"{time.monotonic_ns()} {event}\n")

if not os.isatty(0):
    assert sys.argv[1] == "exec" and "--ephemeral" in sys.argv
    prompt = sys.stdin.buffer.read()
    marker = (root / "marker").read_bytes()
    assert marker in prompt
    verdict = json.dumps({"decision": "approve", "rationale": "Synthetic build."})
    answer = json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": verdict}})
    if marker == b"check-22":
        # Keep this answer back until the replacement gets its own review.
        record("pending")
        deadline = time.monotonic() + 30
        while not (root / "release").exists():
            if time.monotonic() > deadline:
                sys.exit(1)
            time.sleep(.01)
    else:
        record("verdict")
    print(answer, flush=True)
    sys.exit(0)

tty.setraw(0)
state = None
while True:
    next_state = (root / "show").read_text()
    if next_state != state:
        state = next_state
        data = (root / state).read_bytes()
        record(state)
        written = os.write(1, data)
        assert written == len(data)
    if select.select([0], [], [], .005)[0]:
        data = os.read(0, 1024)
        if not data:
            break
        record("enter" if data == b"\r" else "unexpected")
"""


def check_latency(timings, enforce):
    """The release workflow runs this journey against the GNU Linux archive."""
    assert len(timings) == 20
    assert all(menu <= verdict <= enter for menu, verdict, enter in timings)
    budgets = json.loads((Path(__file__).resolve().parents[1] / "budgets.json").read_text())["budgets"]
    failures = []
    for start, name in enumerate(("menu", "verdict")):
        key = f"approval_{name}_to_enter_ms_p95"
        spec = budgets[key]
        assert spec["runner"] == "linux-approval" and spec["unit"] == "ms"
        # Nearest rank. One delayed scheduler tick cannot set the 95th percentile.
        sample = sorted(timings, key=lambda entry: entry[2] - entry[start])[18]
        p95 = (sample[2] - sample[start]) / 1e6
        print(f"{name.capitalize()} to Enter p95 over 20 synthetic approvals  {p95:.2f} ms")
        if name == "menu":
            # Split the same slow sample. Independent percentiles need not add up.
            menu, verdict, enter = sample
            print(f"That request took {(verdict - menu) / 1e6:.2f} ms to reach a verdict "
                  f"and {(enter - verdict) / 1e6:.2f} ms to deliver Enter.")
        if enforce and p95 > spec["max"]:
            failures.append(f"{key} took {p95:.2f} ms, above {spec['max']} ms")
    if failures:
        raise AssertionError("\n".join(failures))


# spec[verify approval-request.reread]
# spec[verify health.review.outcomes]
def check_delivery(vapor, home, env, account, frame, request, running, *, enforce=False):
    """Match the host's decisions with the reviews and keys seen in the PTY."""
    root = home / "delivery"
    root.mkdir()
    profile = root / "profile"
    profile.mkdir()
    codex = home / "bin/codex"
    codex.write_text("#!" + sys.executable + "\n" + CODEX)
    codex.chmod(0o700)
    fixture = dict(account, id="codex:fixture", provider="codex", config_dir=str(profile))
    assert request("/v1/accounts", fixture)[0] // 100 == 2
    (root / "idle").write_text(frame("CODEX_IDLE"))
    (root / "unknown").write_text("\x1b[2J\x1b[HWorking")
    (root / "show").write_text("idle")
    events = root / "events"

    def show(name):
        update = root / "next"
        update.write_text(name)
        update.replace(root / "show")

    expected = ["idle"]

    def observed():
        if not events.exists():
            return False
        lines = [line.split() for line in events.read_text().splitlines()]
        names = [name for _, name in lines]
        assert names == expected[:len(names)], names
        if names == expected:
            return [int(stamp) for stamp, _ in lines]
        return False

    def decisions(states):
        # A reply can include a request before its final update. Require the
        # whole prefix, in order. Report just the sequence and outcome, never
        # the command, review text, profile or session identifier.
        observed_states = []

        def settled():
            code, reply = request(f"/v1/tasks/{task['id']}/approvals")
            assert code == 200
            rows = reply["approvals"]
            observed_states[:] = [(r["approval_id"].rsplit("/", 1)[-1], r["state"],
                                   r.get("withdrawn_on")) for r in rows]
            if [r["state"] for r in rows] == states:
                return rows
            return None

        try:
            return wait_for(settled, "missing approval update", 10)
        except RuntimeError as error:
            raise AssertionError(f"expected {states}, observed {observed_states}") from error

    # Only the disposable home's private Health database is in scope.
    def health(*args):
        return subprocess.check_output([vapor, "health", *args], cwd=home, env=env, timeout=5)

    def measured():
        report = json.loads(health("--json"))["development"]
        assert report["enabled"]
        approvals = report["current"]["approvals"]
        if approvals["approved"] + approvals["withdrawn"] == len(markers):
            return approvals
        return None

    health("development", "on")
    # The child must ask the reviewer even for commands eligible for a local rule.
    settings = home / ".config/vapor/approvals.json"
    with settings.open("x") as config:
        json.dump({"fast_allow": False, "local_ml": False}, config)
    with process([vapor, "codex", "--no-primer", "--approvals", "auto"], home / "project",
                 dict(env, VAPOR_CODEX_BIN=str(codex), VAPOR_DISABLE_UPDATES="1")) as wrapper:
        task = wait_for(lambda: running(wrapper.pid), "Codex wrapper did not enroll")
        wait_for(observed, "missing Codex prompt")
        markers = []

        def ask(number, *, pending=False):
            marker = f"check-{number:02}"
            markers.append(marker)
            (root / "marker").write_text(marker)
            menu = f"menu-{len(markers)}"
            lines = [
                "  Would you like to run the following command?", "",
                "  Thread: /root/build", "", "  Environment: local", "",
                "  Reason: Check the build output.", "",
                "  $ python3 scripts/build.py --target", f"    {marker}", "",
                "› 1. Yes, proceed (y)",
                "  2. Yes, and don't ask again for commands that start with",
                "     python3 scripts/build.py (p)",
                "  3. No, and tell Codex what to do differently (esc)", "",
                "  Press enter to confirm or esc to cancel or o to open thread",
            ]
            (root / menu).write_text("\x1b[?2026h\x1b[2J\x1b[H" + "\r\n".join(lines) + "\x1b[?2026l")
            show(menu)
            expected.extend([menu, "pending"] if pending else [menu, "verdict", "enter"])
            return wait_for(observed, f"missing response to {menu}", 10)[-3:]

        def close(screen, states):
            expected.append(screen)
            show(screen)
            assert len(states) == len(markers)
            rows = decisions(states)
            assert observed()
            return rows

        # A different command confirms the previous Enter. The last one
        # needs a complete return screen before we repeat it verbatim.
        timings = [ask(number) for number in range(1, 21)]
        accepted = ["approved"] * 20
        close("idle", accepted)
        ask(20)
        close("unknown", accepted + ["withdrawn"])

        # Leave the question on screen. Vapor must ask the person to finish
        # the choice, without pressing Enter again. Then check recovery.
        ask(21)
        decisions(accepted + ["withdrawn", "escalated"])
        close("idle", accepted + ["withdrawn"] * 2)
        # A stalled judge must not block the next review or answer for it.
        ask(22, pending=True)
        try:
            ask(23)
        finally:
            (root / "release").touch()
        rows = close("idle", accepted + ["withdrawn"] * 3 + ["approved"])
        causes = ["menu_disappeared", "client_moved_on", "different_request"]
        assert [r["withdrawn_on"] for r in rows[20:23]] == causes
        assert len({r["approval_id"] for r in rows}) == len(markers)
        assert all(marker in r["summary"] for marker, r in zip(markers, rows))
        # Health writes asynchronously. Compare its final counts to both ends.
        stats = wait_for(measured, "missing approval measurements", 10)
        assert stats["auto"] == len(rows) and stats["approved"] == 21
        assert stats["withdrawn_on"] == {cause: 1 for cause in causes}
        assert stats["request_to_write_ms"]["count"] == expected.count("enter")
        assert stats["verdict_to_write_ms"]["count"] == expected.count("verdict")
        assert stats["acceptance_ms"]["count"] == stats["approved"]
        assert stats["withdrawn_ms"]["count"] == len(causes)
        assert stats["sources"] == {"terminal": len(rows)}
        assert stats["terminal_answers"] == {"accepted": 21, "left_standing": 1, "unconfirmed": 1}
        # The deliberately ignored Enter is the only technical handoff.
        # The replaced review and the unexplained clear had no decision.
        rate = stats["technical_handoffs"]
        assert (rate["numerator"], rate["denominator"]) == (1, 22), rate
        starts = stats["reviewer_starts"]
        assert starts["started"] == starts["spawn_ms"]["count"] == len(rows), starts
        assert starts["first_output_ms"]["count"] == expected.count("verdict"), starts
        assert observed()
        check_latency(timings, enforce)
    health("development", "off")
    settings.unlink()


def check_trail(vapor, home, env, page, session):
    """Read the same host page through the bundled helper without a local ledger."""
    unused = home / "unused.db"
    raw = subprocess.check_output(
        [vapor, "trail", "--db", unused, "session-waits", "--session", session, "--events-page",
         "--host", page["host"], "--log", page["log"], "--after", "0"],
        input=json.dumps(page).encode(), cwd=home, env=env, timeout=10,
    )
    assert not unused.exists() and session.encode() not in raw
    report = json.loads(raw)
    assert report["coverage"]["next"] == page["next"]
    choices = report["launch_choices"]
    assert choices["choices_observed"] == 2 and choices["unsupported_events"] == 0
    folder = choices["by_kind"]["folder_trust"]
    assert folder["phases"] == dict(presented=2, waiting_for_person=1, withdrawn=1,
                                    input_written=1, client_advanced=1)


# spec[verify library.capture.prompt-links+2]
def check_input(home, frame, subject, instance, person, draw, received, request):
    """Compare the child's bytes with the reviewed text, separately from host receipts."""
    # Only the disposable host opts in. The child already proposed one article.
    # Compare the person's kept links, including while a PTY claim is unsettled.
    panel = dict(host_id=subject["host_id"], kind="session", id=subject["task_id"])
    policy = dict(host_id=panel["host_id"])
    assert request("/v1/links/status", policy, True) == (200, dict(policy, enabled=False, revision=0))
    assert request("/v1/links/on", dict(policy, revision=0), True) == (200, dict(policy, enabled=True, revision=1))

    def kept(*names):
        code, body = request("/v1/links/list", dict(subject=panel, filter={"kept": True}), True)
        assert code == 200
        assert sorted(hit["item"]["url"] for hit in body["hits"]) == sorted(
            "https://example.org/" + name for name in names)

    first = "Keep  both résumé files. https://example.org/direct"
    second = "Read https://example.org/cove"
    third = "Skip https://example.org/disabled"
    for name, text in (("first", first), ("second", second), ("third", third)):
        (home / name).write_text(frame("CLAUDE_IDLE").replace("❯ ", "❯ " + text))
    (home / "working").write_text(frame("CLAUDE_WORKING"))
    (home / "approval").write_text(frame("CLAUDE_COMMAND_APPROVAL"))
    prefix = received()

    def call(op, data):
        return person("input", op, data)

    def available(idle):
        code, state = call("read", subject)
        if code == 200 and state["idle"] is idle:
            target = state["target"]
            assert target["subject"] == subject and target["instance"] == instance
            return state

    def send(offer, n, text, timing):
        request_id = f"{n:032x}"
        message = dict(target=offer["target"], prompt_revision=offer["prompt_revision"],
                       request_id=request_id, text=text, timing=timing)
        assert call("send", message) == (200, dict(request_id=request_id, phase="queued"))
        return dict(subject=subject, request_id=request_id)

    def settled(key, phase):
        return call("status", key) == (200, dict(request_id=key["request_id"], phase=phase))

    def echo(before, text, name, *prior):
        pasted = before + text.encode()
        wait_for(lambda: received() == pasted, "expected the reviewed line without Enter")
        kept(*prior)
        draw(name)
        entered = pasted + b"\r"
        wait_for(lambda: received() == entered, "expected one Enter after the echo")
        draw("working")
        return entered

    initial = wait_for(lambda: available(True), "missing input at the idle editor")
    target = initial["target"]
    stale = dict(target, generation=("b" if target["generation"][0] == "a" else "a") + target["generation"][1:])
    draft = dict(request_id="a" * 32, text="Skip https://example.org/refused", timing="reply",
                 prompt_revision=initial["prompt_revision"])
    assert call("send", dict(draft, target=stale))[0] in (None, 409)
    kept()
    sent = send(initial, 1, first, "reply")
    one = echo(prefix, first, "first")
    wait_for(lambda: settled(sent, "submitted"), "missing reply acknowledgment")
    busy = wait_for(lambda: available(False), "missing busy input offer")
    assert call("send", dict(draft, target=busy["target"]))[0] in (None, 409)
    kept("direct")
    cancelled = send(busy, 2, "Cancel https://example.org/cancelled", "queue")
    assert call("cancel", cancelled) == (200, dict(request_id=cancelled["request_id"], phase="cancelled"))
    queued = send(busy, 3, second, "queue")
    assert send(busy, 3, second, "queue") == queued
    draw("approval")
    wait_for(lambda: call("read", subject)[0] in (None, 404), "permission must suspend replies")
    assert received() == one and settled(queued, "queued")
    kept("direct")
    draw("idle")
    both = echo(one, second, "second", "direct")
    wait_for(lambda: settled(queued, "submitted"), "missing queued reply acknowledgment")
    draw("idle")
    ready = wait_for(lambda: available(True), "missing input after the short turn")
    assert ready["target"] == target and ready["prompt_revision"] != initial["prompt_revision"]
    assert call("send", dict(draft, target=target))[0] in (None, 409)
    assert settled(cancelled, "cancelled") and received() == both
    kept("direct", "cove")
    assert request("/v1/links/off", dict(policy, revision=1), True) == (200, dict(policy, enabled=False, revision=2))
    disabled = send(ready, 4, third, "reply")
    all_input = echo(both, third, "third", "direct", "cove")
    wait_for(lambda: settled(disabled, "submitted"), "missing opt-out reply acknowledgment")
    kept("direct", "cove")
    draw("idle")
    return all_input


# spec[verify notification.needs-you.declared]
def check_permissions(home, request, subject):
    def declare(case):
        marker = home / "ask-permission.tmp"
        marker.write_text(case)
        marker.rename(home / "ask-permission")
        return home / ("decision-" + case)

    def result(path):
        wait_for(path.exists, "missing permission receipt", seconds=22)
        return json.loads(path.read_text())

    def records():
        status, view = request("/v2/notifications?all=1&session=" + subject["task_id"])
        assert status == 200
        return [r for r in view["notifications"] if r["title"] == "Write fixture.txt?"]

    for mismatch in ["unbound", "wrong-task"]:
        denied, output = result(declare(mismatch))
        assert denied and not output and not records()
    previous = set()
    cases = [("expire", 3), ("allow_once", 0), ("interrupted", None), ("reject_once", 6)]
    for index, (case, expected) in enumerate(cases):
        path = declare(case)

        def newest():
            fresh = [r for r in records() if r["id"] not in previous]
            assert len(fresh) <= 1
            assert fresh or not path.exists(), "the session did not declare one permission"
            return fresh[0] if fresh else None

        row = wait_for(newest, "no declared permission", seconds=18)
        previous.add(row["id"])
        assert row["refs"] == {"session": subject["task_id"]} and row["need"] == "permission"
        assert row["origin"] == {"how":"declared", "signal":"agent"} and row["count"] == 1
        assert row["request"] == {"answer":{"kind":"approval"}, "answer_path":"mailbox",
                                  "actions":[{"id":"allow_once","label":"Allow once"},
                                             {"id":"reject_once","label":"Reject once"}],
                                  "expires":row["request"]["expires"]}
        assert row["request"]["expires"] > row["opened"]
        route = "/v2/notifications/" + row["id"] + "/answer"
        decision = dict(request_id=f"{index+1:032x}", action="reject_once" if case == "reject_once" else "allow_once",
                        seen_updated=row["updated"], host_id=subject["host_id"])
        if case == "interrupted":
            # A late Allow once cannot answer the next request, even for the same action.
            (home / "interrupt-ask").touch()
            code, out = result(path)
            assert code and not out
            assert request(route, decision, True)[0] == 200
            continue
        if case != "expire":
            stale = dict(decision, request_id=f"{index+10:032x}", seen_updated="2000-01-01T00:00:00.000Z")
            assert request(route, stale, True)[0] == 409
            assert request(route, decision, True)[0] == 200
        code, out = result(path)
        assert code == expected, (case, code)
        assert request(route, dict(decision, action="allow_once", request_id=f"{index+20:032x}"), True)[0] == 409
        final = request("/v2/notifications/" + row["id"])[1]["resolution"]
        if case == "expire":
            assert not out and final["reason"] == "expired"
        else:
            assert final["action"] == case and final["reason"] == "answered"
            assert json.loads(out) == dict(id=row["id"], session=subject["task_id"],
                                           host=subject["host_id"], title=row["title"],
                                           expires=row["request"]["expires"], resolution=final)
    assert len(records()) == len(cases)


def exercise(binaries, home, parent_namespace, read_trail, steering=None, paired_input_only=False):
    if parent_namespace is not None:
        helpers["check_namespace"](parent_namespace)
    project, shim, profile = [home / name for name in ("project", "bin", "profile")]
    config = home / ".config/vapor"
    for directory in (project, shim, profile, config):
        directory.mkdir(parents=True, mode=0o700)
    (config / "host-id").write_text("fixture-host\n")
    (config / "host-id").chmod(0o600)
    samples = (Path(__file__).resolve().parents[1] / "crates/vapor-vt/src/samples.rs").read_text()

    def frame(name):
        match = re.search(r'pub const ' + name + r': &str = (".*?");', samples, re.S)
        return ast.literal_eval(match.group(1))

    folder = frame("CLAUDE_FOLDER_QUESTION").replace("/tmp/vapor-fixture/project", str(project))
    folder = folder.replace(" ❯ No, exit", "   No, exit")
    folder = folder.replace("   Yes, I trust this folder", " ❯ Yes, I trust this folder")
    (home / "folder").write_text(folder)
    (home / "idle").write_text(frame("CLAUDE_IDLE"))
    (home / "show").write_text("idle")
    harness = shim / "claude"
    harness.write_text("#!" + sys.executable + "\n" + CHILD)
    harness.chmod(0o700)
    endpoint = home / "host.sock"
    env = {
        "HOME": str(home), "TMPDIR": str(home), "PATH": str(shim) + ":/usr/bin:/bin",
        "FIXTURE_CLI": str(binaries / "vapor"),
        "VAPOR_CLAUDE_BIN": str(harness), "TERM": "xterm",
        "VAPOR_TELEMETRY_DISABLED": "1", "DO_NOT_TRACK": "1",
        "VAPOR_HANDOFF_DIR": str(home / "handoffs"),
    }
    host = [binaries / "vapord", "--state", config / "pool.json", "--probe-interval-secs", "0"]
    if parent_namespace is None:
        env["VAPOR_DAEMON_URL"] = "unix://" + str(endpoint)
        host += ["--socket", endpoint]
    token_path = home / ".local/share/vapor/local-token"

    def request(path, body=None, owner=False, *, raw=False):
        conn = UnixHost(endpoint) if parent_namespace is None else http.client.HTTPConnection("127.0.0.1", 7845, timeout=3)
        headers = {"Content-Type": "application/json"}
        if owner:
            headers["Authorization"] = "Bearer " + token_path.read_text().strip()
        with contextlib.closing(conn):
            try:
                conn.request("GET" if body is None else "POST", path, None if body is None else json.dumps(body), headers)
            except BrokenPipeError:
                # The auth middleware can reject the headers before http.client
                # sends the body. Read that same response and require 401/403
                # below. Never retry or accept a dropped connection as refusal.
                if owner or path != "/v2/paired-session-input/selection":
                    raise
            response = conn.getresponse()
            data = response.read(1024 * 1024)
            if raw:
                return response.status, data
            return response.status, json.loads(data) if data.startswith((b"{", b"[")) else None

    def ready():
        try:
            return token_path.is_file() and request("/v2/meta")[0] == 200
        except OSError:
            return False

    def person(command, op, data):
        route = ("/v2/session-approval/" if command == "approve" else "/v2/session-input/") + op
        if parent_namespace is None or op == "sync":
            return request(route, data, True)
        result = subprocess.run([binaries / "vapor", "sessions", command, op, "--stdin"],
                                input=json.dumps(data).encode(), cwd=project, env=env,
                                capture_output=True, timeout=5)
        if result.returncode == 0:
            return 200, json.loads(result.stdout)
        return None, None

    def approval(op, data):
        return person("approve", op, data)

    def draw(name):
        staged = home / "next"
        staged.write_text(name)
        staged.replace(home / "show")
        witness = home / "drawn"
        wait_for(lambda: witness.is_file() and witness.read_text() == name, "missing fixture redraw")

    def received():
        captured = home / "input"
        return captured.read_bytes() if captured.is_file() else b""

    def check_launch_offer():
        code, meta = request("/v2/meta")
        assert code == 200
        assert any(f["name"] == "files-preview-person-v1" for f in meta["features"])
        assert any(f["name"] == "local-session-input-v1" for f in meta["features"])
        # The namespace journey can also run on standalone developer binaries.
        installed = (binaries / "vapor").samefile(binaries / "vapord")
        if paired_input_only or (parent_namespace is not None and installed):
            assert any(f["name"] == "paired-session-input-v1" for f in meta["features"])
            # A packaged host can offer review. A device ID and invented row
            # cannot confer access without a signed-in recipient and approval.
            base = "/v2/paired-session-input/"
            subject = dict(host_id=meta["host"], task_id="unshared", session_id="fixture", created_at_secs=1)
            selection = dict(subject=subject, device_id="test-phone")
            empty = dict(actions=[], views=[])
            assert request(base + "selection", selection)[0] in (401, 403)
            assert request(base + "selection", selection, True) == (200, empty)
            prepare = dict(selection, view_id="g-" + "1" * 32, row_id="r-" + "2" * 32, actions=["reply"])
            assert request(base + "prepare", prepare, True)[0] == 403
            assert request(base + "selection", {"subject": subject}, True) == (200, empty)
            if parent_namespace is not None:
                cmd = [binaries / "vapor", "sessions", "input", "paired", "selection", "--stdin"]
                result = subprocess.check_output(cmd, input=json.dumps(selection).encode(),
                                                 cwd=project, env=env, timeout=5)
                assert json.loads(result) == empty
        assert any(f["name"] == "local-report-enrollment-v1" for f in meta["features"])
        approval, = (f for f in meta["features"] if f["name"] == "local-session-vapor-approve-v1")
        levels = approval.get("levels")
        assert isinstance(levels, list) and "launch-choice-v1" in levels
        launch, = (event for event in meta["event_types"] if event["name"] == "approval.launch.observed")
        assert launch["emitted"] and launch["guarantee"] == "observed"

    def running(pid):
        data = request("/v1/tasks")[1]
        tasks = data if isinstance(data, list) else data.get("tasks", [])
        return next((r for r in tasks if r["pid"] == pid), None)

    account = {"id": "claude:fixture", "label": "Fixture", "provider": "claude", "config_dir": str(profile),
               "readiness": "ready", "usage": None, "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": True}
    with process(host, project, env) as daemon:
        wait_for(ready, "private daemon did not start")
        check_launch_offer()
        if paired_input_only:
            return
        if steering:
            return steering(binaries / "vapor", home, env, account, frame, request, running, person)
        check_delivery(binaries / "vapor", home, env, account, frame, request, running,
                       enforce=parent_namespace is not None)
        assert request("/v1/accounts", account)[0] // 100 == 2
        with process([binaries / "vapor", "claude", "--no-primer", "--approvals", "off"], project, env) as wrapper:
            wait_for((home / "child-started").is_file, "no private PTY")
            task = wait_for(lambda: running(wrapper.pid), "no enrolled wrapper")
            subject = dict(host_id="fixture-host", task_id=task["id"], session_id=task["session_id"], created_at_secs=task["created_at_secs"])

            def effective(on):
                code, status = approval("read", subject)
                return status if code == 200 and status["applied"] and status["enabled"] == on else None

            first = wait_for(lambda: effective(True), "no initial acknowledgment")
            code, page = request("/v2/events?after=0&limit=500")
            assert code == 200
            starts = [e["subject"] for e in page["events"] if e["type"] == "session.started"
                      and e["data"].get("wrapper_session") == subject["session_id"]]
            assert starts == ["session/" + task["id"]], "session start was not filed under the attached session"
            code, post = request("/v1/forum/posts?project=fixture", {
                "title": "Session handoff", "body_md": "Fixture delivery", "author_label": "Fixture"
            }, owner=True)
            assert code == 200
            (home / "enrolled-id").write_text(task["id"])
            (home / "post").write_text(post["id"])
            pixel = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4zyAIAAMSARFS3YtOAAAAAElFTkSuQmCC")
            (home / "point.png").write_bytes(pixel)
            (home / "check-files").touch()
            wait_for(lambda: any(home.glob("files-*")), "first client did not check its files")
            assert (home / "files-ok").exists(), (home / "files-failed").read_text()
            check_permissions(home, request, subject)
            assert not received() and effective(True) == first
            # spec[verify files.preview.host-reference]
            data = (home / "result.md").read_bytes()
            selection = dict(host=subject["host_id"], task=subject["task_id"], session=subject["session_id"],
                             provider="claude", created_at_secs=subject["created_at_secs"],
                             file=(home / "file-id").read_text().strip(), sha256=hashlib.sha256(data).hexdigest(),
                             mime="text/markdown", bytes=len(data))

            def preview(body):
                if parent_namespace is None:
                    status, output = request("/v2/files/preview", body, owner=True, raw=True)
                    return output if status == 200 else None
                result = subprocess.run([binaries / "vapor", "files", "preview", "--stdin"],
                                        input=json.dumps(body).encode(), cwd=project, env=env,
                                        capture_output=True, timeout=5)
                if result.returncode == 0:
                    return result.stdout
                assert not result.stdout
                return None

            assert preview(selection) == b""
            assert preview(dict(selection, index=0)) == data
            image = dict(selection, file=(home / "image-id").read_text(), bytes=len(pixel), mime="image/png",
                         sha256=hashlib.sha256(pixel).hexdigest())
            assert preview(dict(image, index=0)) == pixel
            assert preview(dict(selection, index=0, session="other")) is None
            assert preview(dict(selection, index=0, sha256="0" * 64)) is None
            # Even the fixture person credential cannot impersonate the wrapper's PTY observation.
            forged = dict(session_id=subject["session_id"], instance=first["instance"], ordinal=1,
                          kind="folder_trust", phase="client_advanced")
            assert request("/v2/session-approval/launch-choice", forged, owner=True)[0] == 403
            assert first["limits"] == {"permissions": "off", "launch_questions": True, "transient_retries": True}
            change = dict(subject=subject, instance=first["instance"], seen_revision=first["revision"], enabled=False)
            assert approval("set", dict(change, instance="3" * 32))[0] in (None, 409)
            assert approval("sync", dict(sequence=999, session_id=subject["session_id"], instance=first["instance"],
                                         limits=first["limits"], applied_revision=first["revision"]))[0] == 403
            code, status = approval("set", change)
            assert code == 200 and not status["applied"]
            off = wait_for(lambda: effective(False), "no Off acknowledgment")
            draw("folder")
            time.sleep(1.3)
            assert received() == b""
            draw("idle")
            time.sleep(.25)
            assert approval("set", dict(change, seen_revision=off["revision"], enabled=True))[0] == 200
            on = wait_for(lambda: effective(True), "no On acknowledgment")
            draw("folder")
            wait_for(lambda: b"\r" in received(), "the witnessed folder choice was not selected")
            draw("idle")
            time.sleep(.3)
            assert received() == b"\r"
            assert approval("set", change)[0] in (None, 409)
            assert approval("set", dict(change, seen_revision=on["revision"]))[0] == 200
            off = wait_for(lambda: effective(False), "missing pre-restart acknowledgment")
            def launch_choice_trace():
                code, page = request("/v2/events?after=0&limit=500")
                assert code == 200 and page["host"] == "fixture-host"
                observations = [e["data"] for e in page["events"] if e["type"] == "approval.launch.observed"
                                and e["trust"] == "internal" and e["data"].get("wrapper_session") == subject["session_id"]]
                if not any(o["phase"] == "client_advanced" for o in observations):
                    return None
                assert all(set(o) == {"wrapper_session", "choice_id", "kind", "phase"} for o in observations)
                assert all(o["kind"] == "folder_trust" for o in observations)
                observed = {}
                for o in observations:
                    observed.setdefault(o["choice_id"], []).append(o["phase"])
                assert ["presented", "waiting_for_person", "withdrawn"] in observed.values()
                assert ["presented", "input_written", "client_advanced"] in observed.values()
                return observed, page
            trace, page = wait_for(launch_choice_trace, "no scoped, confirmed launch-choice receipt")
            if read_trail:
                check_trail(binaries / "vapor", home, env, page, subject["session_id"])
            delivered = check_input(home, frame, subject, first["instance"], person, draw, received, request)
            daemon.terminate()
            daemon.wait(timeout=5)
            draw("folder")
            time.sleep(1)
            assert received() == delivered
            with process(host, project, env):
                wait_for(ready, "private host did not restart")
                check_launch_offer()
                draw("idle")
                time.sleep(.6)
                draw("folder")
                again = wait_for(lambda: effective(False), "private wrapper did not rebind the Off choice")
                assert (again["subject"], again["instance"], again["revision"]) == (subject, off["instance"], off["revision"])
                # spec[verify files.agents.scoped-access] spec[verify forum.compat.v1-routes]
                (home / "recheck-files").touch()
                wait_for(lambda: (home / "recheck-ok").exists() or (home / "recheck-failed").exists(),
                         "the original client did not retry after host restart")
                assert (home / "recheck-ok").exists(), "the running client lost Forum or Files on restart"
                assert received() == delivered
                after_restart, _ = launch_choice_trace()
                assert all(after_restart.get(key) == phases for key, phases in trace.items())

    # spec[verify files.agents.scoped-access]
    # Withhold only the disposable host's launch credential. The same silent
    # client must gain access when it returns, without a second start event.
    with process(host, project, env) as idle_host:
        wait_for(ready, "private host did not return for the idle launch")
        held = home / "withheld"
        token_path.rename(held)
        with process([binaries / "vapor", "claude", "--no-primer", "--approvals", "off"],
                     project, dict(env, FIXTURE_IDLE="1")) as wrapper:
            try:
                wait_for((home / "idle-waiting").exists, "the idle client did not start without access", 10)
            finally:
                held.rename(token_path)
            (home / "idle-restored").touch()
            wait_for((home / "idle-authorized").exists, "the idle session could not enroll after launch", 10)
            subject = wait_for(lambda: running(wrapper.pid), "no idle wrapper record")
            def start_count():
                code, page = request("/v2/events?after=0&limit=500")
                assert code == 200
                return sum(e["type"] == "session.started" and e["data"].get("wrapper_session") == subject["session_id"]
                           for e in page["events"])
            assert start_count() == 1
            # The disposable profile has no conversation text. Only its personal
            # client can change the policy, even with a live session on this host.
            summaries = "/v1/history/auto-summaries"
            assert request(summaries, owner=True)[1]["revision"] == 0
            settings = {"action":"on", "source":"claude", "daily_fuel":2, "turn_fuel":1}
            assert request(summaries, settings, owner=True)[1]["enabled"]
            idle_host.terminate()
            idle_host.wait(timeout=5)
            with process(host, project, env):
                wait_for(ready, "private host did not restart for the idle session")
                (home / "idle-restarted").touch()
                wait_for((home / "idle-renewed").exists, "the silent session lost access on restart", 20)
                assert start_count() == 1 and wrapper.poll() is None
                policy = request(summaries, owner=True)[1]
                assert policy["enabled"] and policy["used_microfuel"] == 0 and policy["revision"] == 1
                assert not request(summaries, {"action":"off"}, owner=True)[1]["enabled"]
                (home / "idle-exit").touch()
                assert wrapper.wait(timeout=10) == 0
                # Earlier test wrappers were interrupted. Their sockets should
                # disappear at the next launch and this one on a normal exit.
                assert not any((home / ".local/state/vapor/session-links").glob("*")), "left a session socket behind"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path, help="extracted binaries or a verified release archive")
    parser.add_argument("--person-cli", type=int, metavar="PARENT_NETNS_INODE")
    parser.add_argument("--paired-input-only", action="store_true", help="check packaged grant controls offline")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="vsa-", dir="/tmp") as temporary:
        home = Path(temporary).resolve()
        package = args.package.resolve()
        archive_input = not package.is_dir()
        if archive_input:
            extracted = home / "package"
            extracted.mkdir(mode=0o700)
            with tarfile.open(package) as archive:
                archive.extractall(extracted, filter="data")
            (package,) = extracted.iterdir()
        # A release must include the helper. Debug-only builds can exercise the wrapper alone.
        exercise(package, home, args.person_cli, archive_input or any(package.glob("vapor-trail-*")),
                 paired_input_only=args.paired_input_only)
    if args.paired_input_only:
        print("Verified packaged input controls, denied unauthenticated selection and offline grant issuance.")
        sys.exit(0)
    print("Session approval, personal replies, PTY, Files, Forum, private host restart and exact wrapper acknowledgment passed.")
