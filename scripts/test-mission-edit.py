# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT


"""Exercise the host, metered Opus fixture and explicit local review after a restart."""
import hashlib
import json
from pathlib import Path
import runpy
import subprocess
import sys
import time

MODEL = "claude-opus-4-6"
PROMPT = "Check the guide every two hours."
NEXT = 1_893_456_000


def harness(args, home):
    """The private Claude executable checks the actual stdin, model and limits."""
    for flag, value in [("--model", MODEL), ("--tools", ""), ("--max-turns", "1"),
                        ("--max-budget-usd", "0.03000000"), ("--setting-sources", "")]:
        assert args[args.index(flag) + 1] == value
    for flag in ("--restricted", "--no-session-persistence", "--disable-slash-commands",
                 "--safe-mode", "--strict-mcp-config"):
        assert flag in args
    assert PROMPT not in str(args) and home / "src/sample" != Path.cwd()
    data = json.load(sys.stdin)
    assert data == {
        "request": PROMPT, "status": "paused",
        "current": {"title": "Sample", "instructions": "Repair the sample project",
                    "daily_microfuel": "0", "interval_secs": "3600"},
        "schedule": {"kind": "interval", "time_zone": "UTC", "next_at_secs": NEXT, "runs": False},
    }
    with (home / "edit-calls").open("a") as log:
        print("proposal", file=log)
    answer = {"changes": [{"field": "instructions", "after": "Check the guide."},
                          {"field": "interval_secs", "after": "7200"}]}
    print(json.dumps({"type": "result", "num_turns": 1, "modelUsage": {MODEL: {}},
                      "is_error": False, "subtype": "success", "result": json.dumps(answer),
                      "usage": {"input_tokens": 100, "output_tokens": 20,
                                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}))


# spec[verify mission.edit.chat]
def replay(binaries, home, env, sock, host, profile, seed, connection, brief, command, view, history, *, person_cli=False):
    exchange = runpy.run_path(str(Path(__file__).with_name("test-turn-system-mission.py")))["exchange"]

    def post(path, body=None, expected=None):
        return exchange(connection, sock, (home / ".local/share/vapor/local-token").read_text().strip(),
                        "POST", path, body, expected)

    def edit(body, expected=None):
        if not person_cli or expected is not None:
            return post("/v2/missions/sample/edit", body, expected)
        local = env.copy()
        local["VAPOR_DAEMON_URL"] = "http://127.0.0.1:7845"
        reply = subprocess.run(
            [binaries / "vapor", "mission", "edit", "--json-stdin"],
            env=local, cwd=home, input=json.dumps(body).encode(), capture_output=True, timeout=70, check=True,
        )
        assert reply.stdout.endswith(b"\n") and len(reply.stdout) <= 64 * 1024 + 1
        assert b"\n" not in reply.stdout[:-1]
        value = json.loads(reply.stdout)
        assert all(value[key] == body[key] for key in ("host", "id", "request_id", "revision"))
        return value

    trail_bin, = binaries.glob("vapor-trail-*")

    def trail(args, data=None):
        raw = subprocess.check_output([trail_bin, *args], env=env, timeout=15,
                                      input=json.dumps(data).encode() if data is not None else None)
        return json.loads(raw) if raw.strip().startswith(b"{") else None

    (home / "edit-case").write_text(str(Path(__file__).resolve()))
    (home / "fixture-model").write_text(MODEL)
    brief.update(daily_microfuel=0, wake={"kind": "interval", "every_secs": 3600, "next_at_secs": NEXT})
    created = command({"kind": "create", "brief": brief}, 0, "create")
    paused = command({"kind": "pause"}, created["revision"], "pause")
    # spec[verify list.one]
    # A scheduled Mission can be the only row on a new host. Use the
    # configured private socket, then the release namespace on Linux.
    listing_env = env | {"VAPOR_DAEMON_URL": "http://127.0.0.1:7845"} if person_cli else env
    listing = subprocess.check_output(
        [binaries / "vapor", "sessions"], env=listing_env, cwd=home, text=True, timeout=10,
    )
    row, = [line for line in listing.splitlines() if line.startswith("mission/sample ")]
    assert "paused" in row and brief["title"] in row and host in row
    assert brief["instructions"] not in listing
    preview = {"id": "sample", "host": host, "revision": paused["revision"], "request_id": "1" * 32,
               "action": "preview", "prompt": PROMPT}
    assert edit(preview)["kind"] == "unavailable"
    assert not (home / "edit-calls").exists()
    now = int(time.time())
    reset = (now + 1200) // 60 * 60
    (home / "fixture-reset").write_text(str(reset))
    alias = hashlib.sha256(b'anthropic:["fixture-org","fixture-seat"]').hexdigest()
    seed(home, trail, alias, now, reset, "fresh")
    post("/v1/accounts", {"id": "claude:fixture", "label": "Sample", "provider": "claude",
                          "host_id": None, "pinned_host": None, "config_dir": str(profile),
                          "readiness": "ready", "usage": None, "active_sessions": 0,
                          "active_frontier_sessions": 0, "supports_images": True})
    post("/v1/probe")
    forecast = trail(["forecast", "--account", alias, "--model", MODEL, "--fuel", "6"])
    assert forecast["has_reference_price"] and forecast["fit"] == "yes", forecast
    review = edit(preview)
    assert review["kind"] == "proposal" and 0 < review["microfuel"] <= 3_000_000, review
    assert review["schedule"] == {"kind": "interval", "next_at_secs": NEXT, "time_zone": "UTC", "runs": False}
    assert review["changes"] == [
        {"field": "instructions", "before": "Repair the sample project", "after": "Check the guide."},
        {"field": "interval_secs", "before": "3600", "after": "7200"},
    ]
    assert edit(preview) == review and view() == paused
    confirm = {key: review[key] for key in ("id", "host", "revision", "request_id", "proposal_id")}
    confirm["action"] = "apply"
    edit(dict(confirm, wake=True), 422)
    assert edit(dict(confirm, request_id="2" * 32))["kind"] == "stale"
    assert view() == paused and history() == []

    def recover():
        # The socket is bound before the daemon replaces the local token.
        # Wait for a served read before authenticating the first edit.
        assert view() == paused
        assert edit(preview) == review and view() == paused
        receipt = edit(confirm)
        assert receipt["kind"] == "applied" and receipt["new_revision"] == paused["revision"] + 1
        assert receipt["microfuel"] == review["microfuel"] and edit(confirm) == receipt
        expected = dict(paused, revision=receipt["new_revision"])
        expected["brief"] = dict(paused["brief"], instructions="Check the guide.",
                                 wake=dict(paused["brief"]["wake"], every_secs=7200))
        assert view() == expected, (view(), expected)
        assert history() == [] and not (home / "wrappers").exists()
        assert (home / "edit-calls").read_text().splitlines() == ["proposal"]
        interface = "packaged CLI" if person_cli else "local API"
        print(f"Verified a metered {interface} preview, restart, confirmed revision and no pass on a paused Mission.")

    return recover
