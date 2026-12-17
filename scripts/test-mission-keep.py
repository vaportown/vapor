# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Keep a running local session, then explicitly start another child with one prompt."""
from contextlib import closing
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import sqlite3
import subprocess
import time

FIRST = "Check the sample report."
NEXT = "@other Compare the second sample."


def api(home, method, path, payload=None, acting=False):
    connection = runpy.run_path(str(Path(__file__).with_name("test-trail.py")))["UnixHTTP"](home/"v.sock")
    token = (home/".local/share/vapor/local-token").read_text().strip()
    headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
    if acting:
        headers["vapor-acting-session"] = "fixture-acting"
    try:
        connection.request(method, path, headers=headers,
                           body=json.dumps(payload) if payload is not None else None)
        reply = connection.getresponse()
        body = reply.read()
        return reply.status, json.loads(body) if reply.status == 200 else None
    finally:
        connection.close()


def harness(args, home):
    """Called by the disposable provider executable inside each real wrapper."""
    prompt = args[args.index("--") + 1]
    assert prompt in (FIRST, NEXT), args[:3]
    assert Path.cwd() == home / "src" / "sample", "the explicit Mission project changed"
    model = args[args.index("--model") + 1] if "--model" in args else "claude-fable-5"
    if prompt == NEXT:
        assert model == "claude-opus-4-6"
    ident = args[args.index("--session-id") + 1]
    project = Path(os.environ["CLAUDE_CONFIG_DIR"])/"projects"/re.sub(r"[^A-Za-z0-9-]", "-", os.getcwd())
    project.mkdir(parents=True, exist_ok=True)
    source = project / (ident + ".jsonl")
    stamp = datetime.datetime.now(datetime.timezone.utc).isoformat()
    events = [
        {"type": "user", "timestamp": stamp, "uuid": "u-" + ident, "sessionId": ident,
         "message": {"role": "user", "content": prompt}},
        {"type": "assistant", "timestamp": stamp, "uuid": "a-" + ident, "sessionId": ident,
         "message": {"id": "r-" + ident, "role": "assistant", "model": model,
                     "stop_reason": "end_turn", "content": [{"type": "text", "text": "Verified sample."}]}}
    ]
    with source.open("x") as log:
        log.writelines(json.dumps(row) + "\n" for row in events)
    with (home / "started").open("a") as record:
        print(json.dumps([os.getpid(), os.environ["VAPOR_TASK_ID"], os.environ["VAPOR_SESSION_ID"],
                          ident, str(source), prompt]), file=record)
    until = time.monotonic() + 60
    while not (home / "allow-checkpoint").exists():
        if (home / "agent-request").is_file() and prompt == FIRST:
            # A copied synthetic person token cannot turn the running agent into a person.
            attempt = json.loads((home / "agent-request").read_text())
            codes = [api(home, method, path, body)[0] for method, path, body in attempt]
            (home / "agent-request").unlink()
            (home / "status-writing").write_text(json.dumps(codes))
            (home / "status-writing").rename(home / "agent-status")
        assert time.monotonic() < until
        time.sleep(.05)


def replay(directory, home, env, sock, host, profile, eventually, request, limits=False):
    # The additional child uses the host's ordinary routine work route.
    (home / "fixture-model").write_text("claude-opus-4-6")
    # A prompt can mention another known project. The Mission already has its own project.
    (home / "src" / "other" / ".git").mkdir(parents=True)
    request(sock, "POST", "/v1/accounts", {
        "id": "claude:fixture", "label": "Fixture", "provider": "claude", "host_id": None, "pinned_host": None,
        "config_dir": str(profile), "readiness": "ready", "usage": None, "active_sessions": 0,
        "active_frontier_sessions": 0, "supports_images": True})
    launch = request(sock, "POST", "/v1/dispatch", {
        "prompt": FIRST, "provider": "claude", "host_id": host,
        "project": "sample", "cwd": str(home / "src" / "sample")})["task"]
    started = home / "started"
    def starts():
        lines = started.read_text().splitlines(keepends=True) if started.is_file() else []
        return [json.loads(line) for line in lines if line.endswith("\n")]
    pid, task, session, native, source, prompt = eventually(starts, "first session did not start", 16)[0]
    assert task == launch["id"] and prompt == FIRST
    print("first synthetic wrapper started")
    def cli(*args, body=None, rejected=False, extra=None):
        answer = subprocess.run([directory/"vapor", "mission", *args], cwd=home, timeout=12,
                                env=env | {"VAPOR_HOST_ID":host,"VAPOR_AUTH_TOKEN":
                                           (home/".local/share/vapor/local-token").read_text().strip()} | (extra or {}),
                                capture_output=True, text=True, input=None if body is None else json.dumps(body))
        if rejected:
            assert answer.returncode != 0
            return
        assert answer.returncode == 0, answer.stderr
        return json.loads(answer.stdout)

    def read(sql, *params):
        with closing(sqlite3.connect((home/".local/share/vapor/vapor.db").as_uri()+"?mode=ro", uri=True)) as db:
            return db.execute(sql, params).fetchall()
    def steps():
        return read("SELECT * FROM mission_steps WHERE mission=? ORDER BY step", mission)

    def trail(*args):
        answer = subprocess.check_output([directory/"vapor", "trail", *args], env=env, cwd=home, timeout=12)
        return json.loads(answer) if answer.strip().startswith(b"{") else None
    sid = "claude:" + hashlib.sha256(("claude:" + native).encode()).hexdigest()[:24]
    trail("sync", "--claude", source)
    def exchange():
        return trail("chapters", "--from-session", sid, "--expand", "1")["chapters"][0]["turns"][0]["exchange_id"]

    # spec[verify mission.keep.no-copy]
    receipt = exchange()
    actor, = read("SELECT id,kept FROM mission_actors")
    mission, kept = actor
    assert kept == 0
    prior = eventually(steps, "missing first journal step")
    def wrapper():
        owner, owned_task = (home / "wrappers").read_text().split()
        assert owned_task == task
        assert read("SELECT json_extract(record_json,'$.pid') FROM core_tasks WHERE id=?", task) == [(int(owner),)]
        os.kill(int(owner), 0)
        return owner
    stay = read("SELECT * FROM mission_child_stays")
    live = starts()
    subject = {"host_id":host, "task_id":task, "session_id":session, "created_at_secs":launch["created_at_secs"]}
    target = {"request_id":"keep-sample", "subject":subject}
    status, meta = api(home, "GET", "/v2/meta")
    assert status == 200 and "local-session-keep-v1" in [f["name"] for f in meta["features"]]
    eventually(lambda: api(home, "POST", "/v2/session-approval/read", subject)[0] == 200,
               "the first wrapper did not enroll", 16)
    original_wrapper = wrapper()
    feature = "local-mission-limit-preview-v1"
    assert (feature in [f["name"] for f in meta["features"]]) == limits
    attempt = home / "agent-request"
    prompt_path = f"/v2/missions/{mission}/prompt"
    checks = [["POST", "/v2/missions/keep", target], ["GET", "/v2/missions/kept", None],
              ["POST", prompt_path, {"request_id":"compare", "host_id":host, "expected_revision":1, "prompt":NEXT}]]
    if limits:
        checks.append(["POST",f"/v2/missions/{mission}/limits",
                       {"action":"preview","host_id":host,"expected_revision":1,"starts_per_hour":1}])

    def assert_agent_refused(requests):
        status = home / "agent-status"
        status.unlink(missing_ok=True)
        (home / "pending").write_text(json.dumps(requests))
        (home / "pending").rename(attempt)
        eventually(status.exists, "missing session refusal", 6)
        assert json.loads(status.read_text()) == [403] * len(requests), status.read_text()

    assert_agent_refused(checks)
    cli("kept", rejected=True, extra={"VAPOR_SESSION_ID":session})
    assert cli("kept") == {"host_id":host, "missions":[], "next":None}
    for changed, expected in [({"host_id":"elsewhere"},404), ({"session_id":"replacement"},409),
                              ({"created_at_secs":subject["created_at_secs"]+1},409)]:
        wrong = target | {"subject":subject | changed}
        assert api(home, "POST", "/v2/missions/keep", wrong)[0] == expected
    assert api(home, "POST", "/v2/missions/keep", target, acting=True)[0] == 403
    assert api(home, "POST", "/v2/missions/keep", [target["request_id"], subject])[0] == 422
    assert api(home, "POST", "/v2/missions/keep", target | {"subject":list(subject.values())})[0] == 422
    assert read("SELECT id,kept FROM mission_actors") == [(mission, 0)]
    result = cli("keep", "--json-stdin", body=target)
    assert result == target | {"mission":mission, "kept":True}
    assert result == cli("keep", "--json-stdin", body=target)
    assert cli("request", "root", target["request_id"])["entry"] == "done"
    # The original actor routes must protect the same kept Mission and receipt.
    assert_agent_refused([
        ["GET", "/v2/missions/root/requests/" + target["request_id"], None],
        ["POST", "/v2/missions", {"request_id":"new", "start":{"prompt":{"text":"Test"}}}],
        ["POST", f"/v2/missions/{mission}/commands",
         {"request_id":"attempt", "command":"state.set", "args":{"path":"count", "value":1}}],
    ])
    cli("keep", "--json-stdin", body=target | {"subject":subject | {"session_id":"replaced"}}, rejected=True)
    assert read("SELECT id,kept FROM mission_actors") == [(mission, 1)]
    assert read("SELECT * FROM mission_child_stays") == stay
    assert steps()[:len(prior)] == prior
    assert read("SELECT count(*) FROM mission_steps WHERE entry_key='req/root/keep/keep-sample'") == [(1,)]
    assert not read("SELECT 1 FROM mission_effects") and not read("SELECT 1 FROM session_inbox")
    assert len(read("SELECT 1 FROM core_tasks")) == 1
    assert starts() == live and exchange() == receipt
    assert wrapper() == original_wrapper
    os.kill(pid, 0)
    print("verified same running wrapper, native session, Mission, Trail exchange and journal")

    # spec[verify mission.domain.prompt-into]
    def kept():
        page = cli("kept")
        assert page["host_id"] == host and page["next"] is None
        row, = page["missions"]
        assert row["id"] == mission and row["can_prompt"] and row["status"] == "active"
        assert row["project"] == "sample"
        return row
    row = kept()
    assert row["subject"] == subject
    assert cli("kept","--after",mission) == {"host_id":host,"missions":[],"next":None}
    if limits:
        test = Path(__file__).with_name("test-mission-limits.py")
        edit = runpy.run_path(str(test))["Limit"](host, mission, cli, kept, read, starts, eventually)
        edit.preview()
    command = {"request_id":"compare", "host_id":host, "expected_revision":row["revision"], "prompt":NEXT}
    for changed, expected in [({"host_id":"elsewhere"},404), ({"prompt":"  "},422), ({"prompt":"é"*4097},422),
                              ({"expected_revision":row["revision"]-1},409),({"harness":"override"},422)]:
        assert api(home, "POST", prompt_path, command | changed)[0] == expected
    assert api(home, "POST", prompt_path, command, acting=True)[0] == 403
    assert not read("SELECT 1 FROM mission_requests WHERE mission=?", mission)
    accepted = cli("prompt", mission, "--json-stdin", body=command)
    assert accepted == {"mission":mission,"request_id":"compare","entry":"req/compare","state":"queued"}
    assert cli("prompt", mission, "--json-stdin", body=command) == accepted
    assert api(home, "POST", prompt_path, command | {"prompt":"Another prompt"})[0] == 409

    def effect():
        return cli("request", mission, command["request_id"])["effect"] or {}
    eventually(lambda: effect().get("reason") == "waiting_slot", "the second child did not wait for capacity", 15)
    os.kill(pid, 0)
    assert wrapper() == original_wrapper and starts() == live
    if limits:
        edit.confirm()
        assert wrapper() == original_wrapper and starts() == live
    (home / "allow-checkpoint").touch()
    eventually(lambda: len(starts()) == 2, "next session did not launch", 24)
    _, other, other_session, other_native, _, later = starts()[1]
    assert later == NEXT and other != task and other_session != session and other_native != native
    eventually(lambda: effect().get("state") == "ok", "missing launch receipt", 12)
    eventually(lambda: read("SELECT count(*) FROM mission_children WHERE status='exited'") == [(2,)],
               "wrapper exits did not reach the Mission", 16)
    assert kept()["subject"] is None
    assert read("SELECT id,kept,status FROM mission_actors") == [(mission, 1, "active")]
    assert read("SELECT child,mission FROM mission_child_stays ORDER BY seq") == [
        ("session/"+task, mission), ("session/"+other, mission)]
    assert len(starts()) == len((home / "wrappers").read_text().splitlines()) == 2
    assert steps()[:len(prior)] == prior and exchange() == receipt
    print("verified one new named child after capacity returned")
    def recover(disabled=False):
        if disabled:
            assert limits
            assert feature not in [f["name"] for f in api(home,"GET","/v2/meta")[1]["features"]]
            edit.reject_start()
            return
        assert kept()["subject"] is None
        assert cli("keep", "--json-stdin", body=target) == result
        assert cli("prompt", mission, "--json-stdin", body=command) == accepted
        assert effect()["state"] == "ok"
        assert read("SELECT count(*) FROM mission_requests") == [(2,)]
        assert read("SELECT count(*) FROM mission_effects") == [(1,)]
        assert len(starts()) == 2 and exchange() == receipt
        print("recovered both replies after restart without a duplicate launch")
        if limits:
            edit.recover()
    return recover
