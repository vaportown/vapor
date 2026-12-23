# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise release binaries with one synthetic subscription and a private, empty home."""
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


class UnixHTTP(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__("localhost", timeout=15)
        self.path = str(path)

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)


def request(sock, method, path, body=None, expected=200):
    connection = UnixHTTP(sock)
    try:
        data = None if body is None else json.dumps(body)
        # The daemon keeps the person's token beside its state.
        token = (Path(sock).parent / "local-token").read_text()
        headers = {"Content-Type": "application/json", "Authorization": f"Bearer {token}"}
        connection.request(method, path, body=data, headers=headers)
        response = connection.getresponse()
        raw = response.read()
        assert response.status == expected, (path, response.status, raw)
        return json.loads(raw) if raw else None
    finally:
        connection.close()


def session_waits(vapor, root, ledger, page):
    # Exercise both normal inputs with no pre-existing client state or telemetry overrides.
    home = root / "wait-reader"
    home.mkdir()
    env = {"HOME": str(home), "PATH": os.defpath, "TRAIL_DB": str(ledger)}
    before = set(home.rglob("*"))
    digest = hashlib.sha256(ledger.read_bytes()).digest()

    def report(*args, body=None):
        raw = subprocess.check_output([str(vapor), "trail", *args], input=body,
                                      env=env, cwd=home, timeout=5)
        assert b"fixture-session" not in raw and b"cargo test" not in raw
        return json.loads(raw)

    cmd = ("session-waits", "--session", "fixture-session")
    for prefix in ((), ("--db", str(ledger)), ("--d=" + str(ledger),)):
        result = report(*prefix, *cmd)
        assert result["person_wait_seconds_observed"] == 7, result
        assert result["answered_after_escalation"] == 1 and result["unknown_waits"] == 1
    captured = report("--db=" + str(home / "unused"), *cmd, "--events-page",
                      "--host", page["host"], "--log", page["log"], "--after", "0",
                      body=json.dumps(page).encode())
    assert captured["coverage"]["next"] == page["next"] and captured["person_wait_seconds_observed"] is None
    assert set(home.rglob("*")) == before and hashlib.sha256(ledger.read_bytes()).digest() == digest


def summary_calls(bundled, home):
    """Make each Trail call of vapord's session summaries, with one synthetic conversation."""
    native = "00000000-0000-4000-8000-000000000001"
    # vapord derives the same ID from the client's conversation.
    sid = "claude:" + hashlib.sha256(f"claude:{native}".encode()).hexdigest()[:24]
    asked = dict(type="user", uuid="u1", timestamp="2001-01-01T12:00:00.000Z",
                 message=dict(role="user", content="Fix the installer."))
    replied = dict(type="assistant", uuid="u2", timestamp="2001-01-01T12:00:01.000Z",
                   message=dict(id="m1", role="assistant", model="claude-sonnet-4-6", stop_reason="end_turn",
                                content=[dict(type="text", text="Fixed and tested.")]))
    transcript = home / ".claude/projects/fixture" / f"{native}.jsonl"
    transcript.parent.mkdir(parents=True)
    transcript.write_text("".join(json.dumps(dict(row, sessionId=native)) + "\n" for row in (asked, replied)))
    env = {"HOME": str(home), "PATH": os.defpath, "TRAIL_DB": str(home / "trail.db")}

    def helper(*args, **body):
        return json.loads(subprocess.check_output([str(bundled), *args], input=json.dumps(body).encode(),
                                                  env=env, timeout=15))

    helper("sync", "--claude", str(transcript))
    activity = helper("chapters", "--from-session", sid, "--expand", "1")
    chapter, = activity["chapters"]
    turn, = chapter["turns"]
    assert (activity["source"], chapter["first_turn"], chapter["last_turn"], turn["turn"]) == (
        "indexed_activity", 1, 1, 1), activity

    selected = dict(session_id=sid, exchange_id=turn["exchange_id"])
    ready = helper("summary-input", **selected, metadata_only=True)
    assert len(ready["source_revision"]) == 64, ready
    assert ready == dict(selected, action="ready", status="Completed", turn=1, started_at_secs=978350400,
                         source_revision=ready["source_revision"], previous_exchange_id=None,
                         member_exchange_ids=[turn["exchange_id"]]), ready
    assert helper("summary-input", **selected, metadata_only=False) == dict(
        ready, segments=[dict(prompt="Fix the installer.", final_reply="Fixed and tested.")])

    # vapord withdraws a summary after both of these answers.
    gone = dict(session_id=sid, exchange_id="e_" + "0" * 24)
    assert helper("summary-input", **gone, metadata_only=True) == dict(
        action="unavailable", reason="unknown_or_noncanonical_turn")
    document, = helper("history-documents", session_id=sid, exchange_ids=[gone["exchange_id"]])["documents"]
    assert (document["exchange_id"], document["action"]) == (gone["exchange_id"], "suppress"), document

    receipt = helper("helper-receipt", provider="anthropic", model="claude-sonnet-4-6", input=12, output=5,
                     cache_read=0, cache_write=0, cache_write_1h=None)
    assert receipt["microfuel"] > 0 and receipt["basis"], receipt


def replay(directory):
    vapor, vapord = [directory.resolve() / x for x in ("vapor", "vapord")]
    with tempfile.TemporaryDirectory(prefix="trail-") as temporary:
        root = Path(temporary)
        sock = root / "v.sock"
        profile = root / "codex"
        profile.mkdir()
        (root / "other").mkdir()
        epoch = int(time.time())
        reset = epoch + 7200
        (root / "reset").write_text(str(reset))
        fake = root / "native-probe"
        fake.write_text("""#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path
assert 'app-server' in sys.argv and Path(os.environ['CODEX_HOME']).is_dir()
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req:
        continue
    if req['method'] == 'initialize':
        result = {'userAgent':'fixture'}
    elif req['method'] == 'account/read':
        subject = 'fixture-seat' if Path(os.environ['CODEX_HOME']).name == 'codex' else 'different-seat'
        result = {'account':{'type':'chatgpt', 'id':subject, 'planType':'pro'}}
    elif req['method'] == 'account/rateLimits/read':
        result = {'rateLimits':{'primary':{'usedPercent':25,'resetsAt':int((Path(os.environ['HOME'])/'reset').read_text())}}}
    else:
        raise AssertionError(req['method'])
    print(json.dumps({'id':req['id'],'result':result}),flush=True)
""")
        fake.chmod(0o755)
        env = {"HOME": str(root), "PATH": str(Path(sys.executable).resolve().parent) + os.pathsep + os.defpath, "TRAIL_DB": str(root / "trail.db"),
               "VAPOR_CODEX_BIN": str(fake), "VAPOR_DAEMON_URL": "unix://" + str(sock)}
        daemon = subprocess.Popen([str(vapord), "--socket", str(sock), "--state",
                                   str(root / "pool.json"), "--probe-interval-secs", "0"],
                                  env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            limit = time.monotonic() + 10
            # The daemon opens its socket first, and writes the token when its state is loaded.
            while not (sock.is_socket() and (root / "local-token").is_file()):
                if daemon.poll() is not None or time.monotonic() > limit:
                    raise RuntimeError("fixture daemon did not start")
                time.sleep(0.01)
            hosts = request(sock, "GET", "/v1/hosts")
            assert len(hosts) == 1
            account = dict(id="codex:one", provider="codex", label="fixture", config_dir=str(profile),
                           readiness="ready", active_sessions=0, active_frontier_sessions=0, supports_images=True)
            request(sock, "POST", "/v1/accounts", account)
            key = hashlib.sha256(b"openai:fixture-seat").hexdigest()
            prior = [dict(account=key, provider="openai", bucket="primary", plan="pro", reset=reset,
                          at=epoch-(4-i)*600, used=5+i*5) for i in range(4)]
            subprocess.run([str(vapor), "trail", "meter-batch"], input=json.dumps(prior).encode(),
                           env=env, stdout=subprocess.DEVNULL, check=True, timeout=15)
            request(sock, "POST", "/v1/probe")

            def trail(*args):
                return json.loads(subprocess.check_output([str(vapor), "trail", *args], env=env, timeout=15))

            # vapord keeps approvals in memory only when the bundled Trail fails this probe.
            bundled, = directory.resolve().glob("vapor-trail-*")
            summary_calls(bundled, root / "summaries")
            subprocess.run([str(bundled), "record-approvals", "--help"], stdin=subprocess.DEVNULL,
                           stdout=subprocess.DEVNULL, env=env, check=True, timeout=5)
            # Two states of one request, shaped as vapord serializes an ApprovalRecord.
            asked = dict(approval_id="fixture-session/1", session_id="fixture-session", provider="claude",
                         account_id="claude:a", kind="command", summary="cargo test", cwd="/w",
                         state="reviewing", requested_at_secs=epoch)
            approved = dict(asked, state="approved", decided_at_secs=epoch + 1, rationale="Runs the tests.",
                            judge=dict(provider="codex", model="gpt-5.4", account_id="codex:one"))
            for expected in ({"recorded": 2, "unchanged": 0}, {"recorded": 0, "unchanged": 2}):
                stored = subprocess.check_output([str(vapor), "trail", "record-approvals", "--include-text"],
                                                 input=json.dumps([asked, approved]).encode(), env=env, timeout=15)
                assert json.loads(stored) == expected, stored
            events = trail("approvals", "--session", "fixture-session", "--all")
            assert [(e["event"], e["state"], e["summary"]) for e in events] == [
                ("vapor.approval", "reviewing", "cargo test"), ("vapor.approval", "approved", "cargo test")], events
            latest, = trail("approvals", "--session", "fixture-session")
            assert (latest["state"], latest["judge"]["model"]) == ("approved", "gpt-5.4"), latest

            escalated = dict(asked, approval_id="fixture-session/2", state="escalated", decided_at_secs=epoch + 2)
            answered = dict(escalated, state="answered", decided_at_secs=epoch + 9)
            pending = dict(escalated, approval_id="fixture-session/3")
            subprocess.run([str(vapor), "trail", "record-approvals"], input=json.dumps([escalated, answered, pending]).encode(),
                           stdout=subprocess.DEVNULL, env=env, check=True, timeout=15)
            session_waits(vapor, root, Path(env["TRAIL_DB"]), request(sock, "GET", "/v2/events?after=0&limit=500"))

            forecast = trail("forecast", "--account", key, "--fuel", "1")
            meter, = forecast["buckets"]
            assert (meter["plan"], meter["used_percent"], meter["bucket"]) == ("pro", 25, "primary")
            result = trail("advise", "--provider", "codex", "--fuel", "1", "--model", "gpt-5.4")
            assert result["model"] == "gpt-5.4"
            assert result["recommended"] is None
            assert [(c["account"], c["fit"]) for c in result["candidates"]] == [(key, "unknown")]

            # The existing meter display receives a clock estimate even when call coverage
            # is too sparse to answer a fuel budget question.
            limit = time.monotonic() + 10
            while True:
                status = subprocess.check_output([str(vapor), "harness", "status"], env=env, text=True, timeout=10)
                if "primary meter resets before projected exhaustion" in status:
                    break
                if time.monotonic() > limit:
                    raise AssertionError("harness status did not show the observed quota runway")
                time.sleep(0.05)

            lease = request(sock, "POST", "/v1/leases/acquire",
                            dict(session_id="fixture-session",host_id="local",provider="codex",
                                 tier="standard",exclude_accounts=[],allow_model_fallback=False,
                                 allow_cross_provider=False,has_queued_images=False,ttl_secs=60))
            endpoint = "/v1/trail/leases/" + str(lease["token"])
            binding = request(sock, "GET", endpoint)
            assert binding["account"] == key and binding["daemon_host"] == hosts[0]["host_id"]
            # Reconfiguring the enrollment invalidates its original lease, even after
            # the other profile has produced a valid new observation.
            account["config_dir"] = str(root / "other")
            request(sock, "POST", "/v1/accounts", account)
            assert trail("advise", "--provider", "codex", "--fuel", "1")["candidates"][0]["account"] is None
            request(sock, "POST", "/v1/probe")
            new_key = hashlib.sha256(b"openai:different-seat").hexdigest()
            assert trail("advise", "--provider", "codex", "--fuel", "1")["candidates"][0]["account"] == new_key
            request(sock, "GET", endpoint, expected=404)
            assert request(sock, "POST", "/v1/leases/release", {"token": lease["token"]})["released"]
            request(sock, "GET", endpoint, expected=404)
        finally:
            daemon.terminate()
            daemon.wait(timeout=10)
            daemon.stderr.close()
    print("Verified native meter, budget uncertainty, lease evidence and enrollment-change recovery.")


if __name__ == "__main__":
    replay(Path(sys.argv[1]) if len(sys.argv) > 1 else Path("target/debug"))
