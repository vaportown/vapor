# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Synthetic turn-summary Mission journey, invoked by test-mission-lifecycle.py."""
import hashlib
import json
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager


@contextmanager
def verifying(home, eventually, pool, read, command="summary-verify"):
    """Hold an in-flight read at the source check without changing its result."""
    arm = home / ("block-" + command)
    barrier = home / ("holding-" + command)
    arm.touch()
    try:
        pending = pool.submit(read)
        eventually(barrier.exists, "The host did not start source verification", 5)
        yield pending
    finally:
        arm.unlink(missing_ok=True)
        barrier.unlink(missing_ok=True)


# spec[verify summary.chapter.latest]
def cross_publication(home, eventually, issue, read):
    pause = home / "observe-first-preview"
    with ThreadPoolExecutor(max_workers=3) as pool:
        try:
            pause.touch()
            with (verifying(home, eventually, pool, read, "summary-input") as excerpt,
                  verifying(home, eventually, pool, read) as starting):
                effect = pool.submit(issue, "eligible-context")
                calls = home / "digest-operating-calls"
                eventually(lambda: calls.read_text().splitlines() == ["1", "2"], "No second preview", 5)
            # The helper records its call after preview registration and waits
            # for us. Release both in-flight readers before spending any of
            # their refresh window on the independent comparison.
            preview = read()
            assert preview[0]["pending_turn"]["turn"] == 2
            observed = starting.result(timeout=6)
            delayed = excerpt.result(timeout=6)
            with verifying(home, eventually, pool, read) as publishing:
                pause.unlink()
                receipt = effect.result(timeout=6)
            # The settled receipt likewise fixes the publication boundary.
            finished = read()
            assert finished[0]["latest_turn"]["turn"] == 2
            published = publishing.result(timeout=6)
            assert observed == preview, ("lost the chapter when the helper started", observed)
            assert delayed == preview, ("lost the chapter while checking the excerpt", delayed)
            assert published == finished, ("lost the chapter at publication", published)
            return receipt
        finally:
            pause.unlink(missing_ok=True)


def exchange(connection, socket, token, method, path, payload=None, expected_status=None):
    # A busy host explicitly asks a wrapper to resend the same report ID.
    # Never replay other writes, ambiguous disconnects or expected refusals.
    report = (method == "POST" and path == "/v2/events/reports" and expected_status is None
              and isinstance(payload, dict) and isinstance(payload.get("id"), str) and payload["id"])
    body = json.dumps(payload) if payload is not None else None
    for attempt in range(4):
        client = connection(socket)
        try:
            client.request(method, path, body=body,
                           headers={"Content-Type": "application/json", "Authorization": "Bearer " + token})
            reply = client.getresponse()
            if expected_status is not None:
                assert reply.status == expected_status, (method, path, reply.status)
                reply.read()
                return None
            if report and reply.status == 503 and attempt < 3:
                reply.read()
            else:
                assert 200 <= reply.status < 300, (method, path, reply.status)
                return json.loads(reply.read())
        finally:
            client.close()
        time.sleep(.05 * 2 ** attempt)


def replay(binaries, home, env, socket, host, profile, seed, eventually, connection, automatic=False, grouped_prompts=None):
    token=(home/"local-token").read_text().strip()

    def api(method,path,payload=None,expected_status=None):
        return exchange(connection, socket, token, method, path, payload, expected_status)

    trail_bin,=binaries.glob("vapor-trail-*")
    def trail(args,data=None):
        raw=subprocess.check_output([trail_bin,*args],env=env,input=json.dumps(data).encode() if data is not None else None)
        return json.loads(raw) if raw.strip().startswith(b"{") else None

    (home/"fixture-model").write_text("claude-sonnet-4-6")
    now=int(time.time())
    reset=(now+1200)//60*60
    (home/"fixture-reset").write_text(str(reset))
    account = {"id":"claude:fixture","label":"Sample","provider":"claude","host_id":None,
        "pinned_host":None,"config_dir":str(profile),"readiness":"ready","usage":None,
        "active_sessions":0,"active_frontier_sessions":0,"supports_images":True}
    alias=hashlib.sha256(b'anthropic:["fixture-org","fixture-seat"]').hexdigest()
    # spec[verify helper.headroom] spec[verify summary.turn.automatic]
    # Start with a new subscription, before Trail can learn fuel per percentage
    # point. Grouped prompts and explicit grants exercise a calibrated session.
    weekly = automatic and grouped_prompts is None
    if weekly:
        (home / "fixture-weekly").touch()
    else:
        seed(home,trail,alias,now,reset,"fresh")
    def sign_in():
        api("POST", "/v1/accounts", account)
        api("POST", "/v1/probe")
        report = trail(["forecast","--account",alias,"--model","claude-sonnet-4-6","--fuel","2"])
        assert report["has_reference_price"] and report["fit"] == ("unknown" if weekly else "yes"), report
        if weekly:
            assert {b["bucket"]:b["model_scope"] for b in report["buckets"]} == {
                "weekly":"shared", "group-fable-weekly":"inapplicable"}, report
    if automatic:
        # The enrollment may use the local alias instead of the installation ID.
        account["pinned_host"] = "local"
        api("POST", "/v1/accounts", account | {"readiness":"signed_out"})
    else:
        sign_in()

    native="00000000-0000-4000-8000-000000000011"
    source=home/".claude"/"projects"/"sample"/(native+".jsonl")
    source.parent.mkdir(parents=True)
    events=[
        {"type":"user","timestamp":"2026-10-01T12:00:01Z","uuid":"u1","sessionId":native,
         "message":{"role":"user","content":"Review the sample."}},
        {"type":"assistant","timestamp":"2026-10-01T12:00:02Z","uuid":"a1","sessionId":native,
         "message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","stop_reason":"end_turn",
                    "content":[{"type":"text","text":"Checked the sample."}]}}]
    source.write_text("".join(json.dumps(row)+"\n" for row in events))
    trail(["sync","--claude",source])
    sid="claude:"+hashlib.sha256(("claude:"+native).encode()).hexdigest()[:24]
    indexed=trail(["chapters","--from-session",sid,"--expand","1"])
    eid=indexed["chapters"][0]["turns"][0]["exchange_id"]
    meta=trail(["summary-input"],{"session_id":sid,"exchange_id":eid,"metadata_only":True})
    assert meta["action"]=="ready",meta
    if automatic:
        # A child of the test client keeps a private wrapper identity alive.
        # Closing its input at context exit also covers a failed assertion.
        with subprocess.Popen([sys.executable, "-I", "-c", "import sys;sys.stdin.read()"],
                              env=env, stdin=subprocess.PIPE) as child:
            return verify_automatic(api, home, host, source, native, events, trail, eventually,
                                    sign_in, grouped_prompts, child.pid)

    mission=api("POST","/v2/missions",{"request_id":"chapter-journey","start":{"prompt":{"text":"Summarize the sample."}}})["mission"]
    commands=f"/v2/missions/{mission}/commands"
    grant={"request_id":"digest","command":"turn.summarize","args":{"session_id":sid,"exchange_id":eid,
          "source_revision":meta["source_revision"],"context":"session_chapter_summaries","vendors":["claude"],
          "retain":"local_summaries","max_microfuel":1_000_000}}
    features={entry["name"] for entry in api("GET","/v2/meta")["features"]}
    with_grid="history-session-summaries-v1" in features
    bound_grid="history-session-summaries-v2" in features
    excerpts="history-reply-excerpt-v1" in features
    if with_grid:
        from urllib.parse import urlencode
        task=api("POST","/v1/sessions/adopt",{"pid":0,"host_id":host,"session_id":"digest-pane",
            "account_id":"claude:fixture","provider":"claude","native_session_id":native,"cwd":str(home)})
        route="/v1/history/chapters?"+urlencode({"task_id":task["id"],"host_id":host,"session_id":"digest-pane"})
        batch_path="/v1/history/session-summaries"
        selection={"task_id":task["id"],"session_id":"digest-pane"}
        def visible(row=selection):
            batch=api("POST",batch_path,{"host_id":host,"tasks":[row]})
            assert batch["host_id"]==host
            return batch["sessions"]
        def verify_binding(rows):
            assert all("trail_session_id" not in row for row in rows)
            if not bound_grid:
                return
            # A matching wrapper alone must not return another conversation's originals.
            wrong="claude:"+("0" * 24)
            assert visible(selection|{"trail_session_id":wrong})==[]
            assert visible(selection|{"trail_session_id":sid})==[row|{"trail_session_id":sid} for row in rows]
            if excerpts:
                assert visible(selection|{"trail_session_id":sid,"reply_excerpt":True})==[row|{"trail_session_id":sid} for row in rows]
        if excerpts:
            # spec[verify summary.final.fallback]
            assert bound_grid
            local=selection|{"trail_session_id":sid,"reply_excerpt":True}
            assert visible(selection|{"trail_session_id":sid})==[]
            assert visible(local|{"trail_session_id":"claude:"+"0"*24})==[]
            assert visible(local|{"session_id":"rebound"})==[]
            replies=visible(local)
            assert len(replies)==1 and replies[0]["source"]=="indexed_activity"
            assert replies[0]["reply_excerpt"]=={"turn":1,"exchange_id":eid,"summary":"Checked the sample."}
            assert replies[0]["latest_turn"]["exchange_id"]==eid
            assert "Review the sample." not in json.dumps(replies)
            assert not (home/"digest-operating-calls").exists()
        pause=home/"observe-first-preview"
        pause.touch()
        assert visible()==[]
    answer=api("POST",commands,grant)
    assert answer==api("POST",commands,grant)
    if with_grid:
        try:
            eventually((home/"digest-operating-calls").exists,"The fixture helper did not start",25)
            preview={"turn":1,"exchange_id":eid,"request":"Review the sample.","response":"Checked the sample."}
            pending=visible()
            verify_binding(pending)
            assert len(pending)==1 and pending[0]["source"]=="indexed_activity",pending
            assert pending[0]["pending_from"]==1 and pending[0]["pending_turn"]==preview,pending
            assert api("GET",route)["pending_turn"]==preview
            assert visible(selection|{"session_id":"rebound"})==[]
        finally:
            pause.unlink()
    def settled():
        effect=api("GET",f"/v2/missions/{mission}/requests/digest").get("effect") or {}
        return effect if effect.get("state") in ("ok","failed","unknown") else None
    effect=eventually(settled,"System Mission did not settle",55)
    assert effect["state"]=="ok",effect
    assert effect["result"]["microfuel"]==450_000 and effect["result"]["revision"]>0,effect
    assert effect["result"]["observation"]=={"policy":"turn.summarize@1","outcome":"done",
        "starts_chapter":True,"outstanding_questions":0},effect
    assert (home/"digest-operating-calls").read_text().splitlines()==["1"]
    assert "Checked the sample." not in json.dumps(effect)
    retained=[row for row in api("GET","/v1/history/prompts?q=sample")["items"] if row["session_id"]==sid]
    assert {row["kind"] for row in retained}=={"turn_summary","chapter_summary"},retained
    if with_grid:
        read=api("GET",route)
        assert read["state"]=="ready" and read["source"]=="supplied_digests",read
        assert read["latest_turn"]=={"turn":1,"exchange_id":eid,"summary":"Checked the sample."},read
        assert read["chapters"][0]["summary"]=="The sample passed verification."
        assert read["chapters"][0]["title"]=="Sample verification"
        summaries=visible()
        verify_binding(summaries)
        assert len(summaries)==1 and summaries[0]["chapter"]==read["chapters"][0]
        assert summaries[0]["latest_turn"]==read["latest_turn"]
        assert "pending_turn" not in summaries[0] and "Review the sample." not in json.dumps(summaries)
        assert visible(selection|{"session_id":"rebound"})==[]
        # A standing local grant covers only later turns. Registering it and replaying
        # an event must never start a subscription while unattended use is unqualified.
        policy_path="/v1/history/summary-grants"
        policy={"grant_id":"observe-sample","host_id":host,"record_id":task["id"],"wrapper_id":"digest-pane",
                "vendor":"claude","retention":"local_summaries","per_turn_microfuel":1_000_000,
                "total_microfuel":2_000_000,"turn_limit":1,"expires_at":now+900}
        assert api("POST",policy_path,policy)=={"state":"awaiting_qualification"}
        assert api("POST",policy_path,policy)=={"state":"awaiting_qualification"}
        selected=policy_path+"/observe-sample"
        assert api("GET",selected)["planned_turns"]==0
        # Append B, then rewrite A without changing either canonical ID. B's
        # own revision remains valid, while its cached predecessor is stale.
        second_rows=json.loads(json.dumps(events))
        second_rows[0].update(uuid="u2",timestamp="2026-10-01T12:01:01Z")
        second_rows[1].update(uuid="a2",timestamp="2026-10-01T12:01:02Z")
        second_rows[1]["message"]["id"]="m2"
        second_rows[1]["message"]["content"][0]["text"]="Reviewed the second sample."
        original=source.read_text()+"".join(json.dumps(row)+"\n" for row in second_rows)
        source.write_text(original)
        trail(["sync","--claude",source])
        second=trail(["chapters","--from-session",sid])["latest_turn"]["exchange_id"]
        if excerpts:
            # spec[verify summary.final.fallback]
            # A completed second turn can wait indefinitely for a new digest.
            # The earlier chapter stays intact while the grid shows this reply.
            earlier=visible(selection|{"trail_session_id":sid})
            assert earlier[0]["latest_turn"]["exchange_id"]==eid and earlier[0]["pending_from"]==2
            assert "reply_excerpt" not in earlier[0]
            newer=visible(local)
            assert newer==[earlier[0]|{"reply_excerpt":{"turn":2,"exchange_id":second,
                "summary":"Reviewed the second sample."}}]
            assert "Review the sample." not in json.dumps(newer)
            verify_reply(api, host, local, newer[0]["reply_excerpt"], "Reviewed the second sample.")
        def report(identifier):
            event={"id":identifier,"type":"session.activity.changed","event":{"type":"session_status",
                "session_id":"digest-pane","activity":"idle","attention":None,"detail":None}}
            before=api("GET","/v2/events?limit=1")["head"]
            api("POST","/v2/events/reports",event)
            api("POST","/v2/events/reports",event)
            appended=api("GET",f"/v2/events?after={before}&limit=64")["events"]
            sequence,=[row["seq"] for row in appended if row["id"]==f"report/digest-pane/{identifier}"]
            return sequence
        def observed(sequence):
            result=api("GET",selected)
            return result if result["last_processed_event"]>=sequence else None
        first=report("late-index-old-turn")
        old=eventually(lambda: observed(first),"Delayed-index event was never observed",35)
        assert old["planned_turns"]==0,"Preconsent turn indexed after the grant became eligible"
        # Another acknowledged report advances the cursor without making a new turn eligible.
        intervening=report("same-old-turn")
        assert eventually(lambda: observed(intervening),"Intervening event was never observed",35)["planned_turns"]==0
        # B remains historical. New work C must fit the single allowed turn.
        from datetime import datetime, timedelta, timezone
        stamp=(datetime.now(timezone.utc)+timedelta(seconds=1)).isoformat()
        third=json.loads(json.dumps(second_rows))
        third[0].update(uuid="u3",timestamp=stamp)
        third[1].update(uuid="a3",timestamp=stamp)
        third[1]["message"]["id"]="m3"
        # More old rows than one worker pass force the persisted cursor to advance.
        delayed=[]
        for i in range(8):
            pair=json.loads(json.dumps(second_rows))
            pair[0].update(uuid=f"lag-u{i}",timestamp=f"2026-10-01T12:02:{i*2:02d}Z")
            pair[1].update(uuid=f"lag-a{i}",timestamp=f"2026-10-01T12:02:{i*2+1:02d}Z")
            pair[1]["message"]["id"]=f"lag-m{i}"
            delayed.extend(pair)
        source.write_text(original+"".join(json.dumps(row)+"\n" for row in delayed+third))
        trail(["sync","--claude",source])
        final=report("observe-2")
        plan=eventually(lambda: observed(final),"Trusted event did not produce a source-verified intent",35)
        assert plan["state"]=="awaiting_qualification" and plan["planned_turns"]==1 and plan["reserved_microfuel"]==0,plan
        assert (home/"digest-operating-calls").read_text().splitlines()==["1"]
        withdrawn=api("DELETE",selected)
        assert withdrawn["state"]=="revoked" and withdrawn["planned_turns"]==withdrawn["reserved_microfuel"]==0,withdrawn
        before=trail(["summary-input"],{"session_id":sid,"exchange_id":second,"metadata_only":True})
        source.write_text(original.replace("Checked the sample.","Revised the sample.",1))
        trail(["sync","--claude",source])
        assert trail(["summary-input"],{"session_id":sid,"exchange_id":second,
            "expected_revision":before["source_revision"]})["action"]=="verified"
        assert api("GET",route)=={"state":"unavailable","reason":"source_unavailable"}
        assert visible()==[]
        if excerpts:
            assert visible(local)==[]
        follow=api("POST","/v2/missions",{"request_id":"next-chapter-journey",
            "start":{"prompt":{"text":"Verify the next description."}}})["mission"]
        second_commands=f"/v2/missions/{follow}/commands"
        def issue(key,exchange=second,metadata=before,allowance=1_000_000):
            req={"request_id":key,"command":"turn.summarize","args":grant["args"]|{
                        "exchange_id":exchange,"source_revision":metadata["source_revision"],"max_microfuel":allowance}}
            api("POST",second_commands,req)
            def result():
                row=api("GET",f"/v2/missions/{follow}/requests/{key}").get("effect") or {}
                return row if row.get("state") in ("ok","failed","unknown") else None
            return eventually(result,"Second digest did not settle",55)
        assert issue("stale-context")["state"]=="failed"
        assert (home/"digest-operating-calls").read_text().splitlines()==["1"]
        if trail_bin.name!="vapor-trail-0.6.0":
            source.write_text(original)
            trail(["sync","--claude",source])
            if excerpts:
                second_effect = cross_publication(home, eventually, issue, lambda: visible(local))
            else:
                second_effect = issue("eligible-context")
            assert second_effect["state"]=="ok" and second_effect["result"]["microfuel"]==450_000,second_effect
            assert (home/"digest-operating-calls").read_text().splitlines()==["1","2"]
            read=api("GET",route+"&expand=1")
            assert read["state"]=="ready" and read["latest_turn"] is None,read
            assert [r["exchange_id"] for r in read["chapters"][0]["turns"]]==[eid,second],read
            assert visible()[0]["latest_turn"]["exchange_id"]==second
            assert visible()[0]["chapter"]["title"]=="Sample rerun"
            if excerpts:
                published=visible(local)
                assert published[0]["latest_turn"]["summary"]=="The second sample passed."
                assert "reply_excerpt" not in published[0]
            # The next turn changes objective. Its single response closes the preceding
            # chapter and opens a new one, without retaining the intermediate title.
            third_rows=json.loads(json.dumps(events))
            third_rows[0].update(uuid="u3",timestamp="2026-10-01T12:02:01Z")
            third_rows[0]["message"]["content"]="Draft the announcement."
            third_rows[1].update(uuid="a3",timestamp="2026-10-01T12:02:02Z")
            third_rows[1]["message"].update(id="m3",content=[{"type":"text","text":"Drafted the news."}])
            source.write_text(original+"".join(json.dumps(row)+"\n" for row in third_rows))
            trail(["sync","--claude",source])
            third=trail(["chapters","--from-session",sid])["latest_turn"]["exchange_id"]
            meta=trail(["summary-input"],{"session_id":sid,"exchange_id":third,"metadata_only":True})
            # The preceding call used 0.45 of this Mission's 1 Fuel allowance.
            with ThreadPoolExecutor(max_workers=1) as pool:
                with verifying(home, eventually, pool, lambda: api("GET", route+"&expand=1")) as opening:
                    boundary = issue("new-objective", third, meta, 500_000)
                assert opening.result(timeout=6) == api("GET", route+"&expand=1")
            assert boundary["state"]=="ok" and boundary["result"]["observation"]["starts_chapter"],boundary
            assert (home/"digest-operating-calls").read_text().splitlines()==["1","2","3"]
            chapters=api("GET",route)["chapters"]
            assert chapters==[
                {"first_turn":1,"last_turn":2,"title":"Sample verified","summary":"The sample passed twice."},
                {"first_turn":3,"last_turn":3,"title":"Release announcement","summary":"The announcement is ready for editing."}]
            current,=visible()
            assert current["chapter"]==chapters[-1] and current["latest_turn"]["exchange_id"]==third
            assert not api("GET","/v1/history/prompts?q=rerun")["items"]
            policy["grant_id"]="withdrawn-by-source"
            api("POST",policy_path,policy)
            active=policy_path+"/withdrawn-by-source"
            changed={"action":"suppress","exchange_id":second}
            api("POST","/v1/history/apply",{"session_id":sid,"changes":[changed,changed]},expected_status=400)
            assert api("GET",active)["state"]=="awaiting_qualification"
            with ThreadPoolExecutor(max_workers=1) as pool:
                with verifying(home, eventually, pool, visible) as withdrawing:
                    api("POST","/v1/history/apply",{"session_id":sid,"changes":[changed]})
                assert withdrawing.result(timeout=6) == []
            assert all(r["latest_turn"]["exchange_id"]==eid for r in visible())
            assert api("GET",active)["state"]=="revoked"
            policy["grant_id"]="after-withdrawal"
            api("POST",policy_path,policy,expected_status=409)
            print("Verified future-only local consent, duplicate session reports, zero automatic Fuel, and withdrawal by the person or the source.")
            print("Verified the first preview, two expanded turns, a stale predecessor, and one call that closed a chapter and opened the next.")
    print("Verified idempotent Mission execution, a 0.45 Fuel measured receipt and locally retained source-bound summaries.")


# spec[verify summary.final.fallback] spec[verify summary.reader.disclosure]
def verify_reply(api, host, selection, excerpt, expected):
    """Open the card's exchange, including when a chapter covers an older answer."""
    from urllib.parse import urlencode
    query = {key: selection[key] for key in ("task_id", "session_id", "trail_session_id")}
    query.update(host_id=host, turn=excerpt["turn"], exchange_id=excerpt["exchange_id"])
    original = api("GET", "/v1/history/turn?" + urlencode(query))
    assert original["state"] == "ready" and original["response"] == expected, original
    assert original["turn"] == query["turn"] and original["exchange_id"] == query["exchange_id"]
    for wrong in [{"turn":query["turn"]+1}, {"session_id":"changed-wrapper"}]:
        stale = api("GET", "/v1/history/turn?" + urlencode(query | wrong))
        assert stale["state"] == "unavailable" and "response" not in stale, stale


def verify_terminal_summary(api, ready, expanded):
    """The terminal journey consumes these exact generated replies, including all media labels."""
    from pathlib import Path
    from urllib.parse import urlencode

    selection = {key: ready[key] for key in ("task_id", "session_id", "trail_session_id")}
    host = ready["host_id"]
    compact = api("POST", "/v1/history/session-summaries",
                  {"host_id": host, "tasks": [selection | {"reply_excerpt": True}]})
    exchange = expanded["chapters"][0]["turns"][1]["exchange_id"]
    turn = selection | {"host_id": host, "turn": 2, "exchange_id": exchange}
    original = api("GET", "/v1/history/turn?" + urlencode(turn))
    revision = original["source_revision"]
    attachment = turn | {"attachment_id": original["attachments"][-1]["id"], "expected_revision": revision}
    media = api("GET", "/v1/history/attachment?" + urlencode(attachment))

    # The disposable host and the revision of its timestamped transcript vary per run.
    fixture = Path(__file__).resolve().parents[1] / "crates/vapor-tui/tests/documents/generated-summary.json"
    expected = json.loads(fixture.read_text())
    for row in expected.values():
        row["host_id"] = host
        if "source_revision" in row:
            row["source_revision"] = revision
    actual = dict(compact=compact, ready=ready, expanded=expanded, full=original, media=media)
    for name, row in actual.items():
        assert row == expected[name], f"Generated {name} differs from the terminal replay"


# spec[verify summary.turn.automatic]
def verify_automatic(api, home, host, source, native, events, trail, eventually, sign_in, grouped_prompts, pid):
    """Use a real daemon with default kernel settings and a synthetic subscription."""
    from contextlib import closing
    from datetime import datetime, timezone
    import sqlite3
    from urllib.parse import parse_qs, urlencode, urlsplit
    path = "/v1/history/auto-summaries"
    # spec[verify routing.config.visible] spec[verify routing.config.conditional-write+2]
    # Review has no prompt, requires no available login, and grants no summary access.
    routing = "/v1/routing/review"
    before = api("GET", routing)
    assert before["host"] == host and not before["managed"]
    assert before["ready"] == [] and before["example"] is None
    prefs = before["preferences"]
    changed = prefs | {"routine": list(reversed(prefs["routine"]))}
    assert prefs != changed
    edit = {"host":host, "expected":prefs, "preferences":changed}
    api("POST", routing, edit | {"host":"elsewhere"}, expected_status=409)
    api("POST", routing, edit | {"preferences":prefs | {"complex":[]}}, expected_status=400)
    assert api("POST", routing, edit) == {"saved":True}
    api("POST", routing, edit, expected_status=409)
    assert api("GET", routing)["preferences"] == changed
    assert api("POST", routing, edit | {"expected":changed,"preferences":prefs}) == {"saved":True}
    initial = api("GET", path)
    assert not initial["enabled"] and initial["host_id"] == host and initial["revision"] == 0
    assert not api("GET", path + "/models")["models"]
    settings = {"action":"on", "source":"claude", "daily_fuel":5, "turn_fuel":1}
    api("POST", path, settings | {"source":"unspecified"}, expected_status=400)
    api("POST", path, settings | {"host_id":"another", "revision":0}, expected_status=409)
    api("POST", path, settings | {"model":"sonnet","effort":"low"}, expected_status=409)
    policy = api("POST", path, settings)
    assert policy["revision"] == 1 and policy["model"] == "sonnet" and policy["effort"] == "low"
    api("POST", path, {"action":"off","host_id":host,"revision":0}, expected_status=409)
    assert policy["enabled"] and policy["used_microfuel"] == 0
    assert policy["daily_microfuel"] == 5_000_000 and policy["per_turn_microfuel"] == 1_000_000

    grid = "rex-session-grid-v1" in {entry["name"] for entry in api("GET", "/v2/meta")["features"]}
    presented = home / "presented.json"

    def presentations():
        return json.loads(presented.read_text()) if presented.exists() else []

    def check_pane():
        rows = presentations()
        assert [row["rank"] for row in rows if "rank" in row] == [0], rows
        assert [row["title"] for row in rows if "title" in row] == [title], rows
        assert all(row["pid"] == pid for row in rows), rows

    title = None

    def bind(wrapper, conversation, provider="claude"):
        nonlocal title
        pane = {"pid": pid, "rex_block": "block:automatic"} if grid and wrapper == "automatic" else {"pid": 0}
        task = api("POST", "/v1/sessions/adopt", {**pane, "host_id":host, "session_id":wrapper,
            "account_id":provider+":fixture", "provider":provider, "native_session_id":conversation, "cwd":str(home)})
        if wrapper == "automatic":
            if grid:
                row = {"task_id":task["id"], "session_id":wrapper, "block_id":pane["rex_block"], "pid":pid}
                title = task.get("title") or task["project"]
                assert title
                position = {"host_id":host, "rows":[row]}
                api("POST", "/v1/rex/session-grid", position, expected_status=204)
                eventually(lambda: any("rank" in cell for cell in presentations()), "Missing initial pane placement")
                check_pane()
                api("POST", "/v1/rex/session-grid", position, expected_status=204)
            verify_panel(api, host, "session", task["id"])
            import runpy
            from pathlib import Path
            runpy.run_path(str(Path(__file__).with_name("test-panel-readers.py")))["verify"](api,host,task["id"])
        return "/v1/history/chapters?" + urlencode({"task_id":task["id"], "host_id":host, "session_id":wrapper})

    def report(wrapper, identifier, activity="idle"):
        event = {"id":identifier, "type":"session.activity.changed", "event":{"type":"session_status",
            "session_id":wrapper, "activity":activity, "attention":None, "detail":None}}
        for _ in range(2):
            api("POST", "/v2/events/reports", event)

    # A session first seen after enabling can still contain pre-consent work.
    earlier = bind("older", native)
    report("older", "old-session")
    calls = home / "digest-operating-calls"
    later = policy["since"] + 1
    time.sleep(max(0, later - time.time() + 0.05))
    assert not calls.exists()

    def fixture(suffix, count):
        conversation = native[:-2] + suffix
        copy = source.with_name(conversation + ".jsonl")
        lines = []
        for ordinal in range(1, count+1):
            user, assistant = json.loads(json.dumps(events))
            for row in (user, assistant):
                row.update(sessionId=conversation, timestamp=datetime.fromtimestamp(later, timezone.utc).isoformat())
            user["uuid"] = f"u{ordinal}"
            assistant["uuid"] = f"a{ordinal}"
            assistant["message"]["id"] = f"m{ordinal}"
            if ordinal == 2:
                assistant["message"]["content"][0]["text"] = "Reviewed the second sample."
                # spec[verify summary.media.context]
                if suffix == "22":
                    user["message"]["content"] = "Review the diagrams."
                    assistant["message"]["content"].extend(
                        {"type":"diagram", "mermaid":f"graph LR\nPrivate-->N{n}",
                         "alt":f"S{n:02} response latency by platform across repeated runs"}
                        for n in range(1, 33))
            if ordinal == 3:
                user["message"]["content"] = "Draft the announcement."
                assistant["message"]["content"][0]["text"] = "Drafted the news."
            if suffix == "68":
                assistant["message"]["content"][0]["text"] = "x" * 65536
            lines.extend((user, assistant))
        copy.write_text("".join(json.dumps(row)+"\n" for row in lines))
        trail(["sync", "--claude", copy])
        return conversation

    # No activity follows the last turn. Signing in after it must restore the
    # pending chapters, but must never revive work cancelled while offline.
    def queued(db, task):
        return db.execute(
            "SELECT seq,due FROM automatic_summary_queue WHERE host=? AND task=? AND attempts=0 "
            "AND seq=(SELECT max(seq) FROM events WHERE host=? AND subject=? AND trust='internal' "
            "AND type IN ('session.ended','session.updated','session.activity.changed'))",
            (host, task, host, "session/" + task)).fetchone()

    def waiting(db, route):
        task = parse_qs(urlsplit(route).query)["task_id"][0]
        def deferred():
            row = queued(db, task)
            if row and row[1] > int(time.time()) + 2:
                return task, row[0]
        return eventually(deferred, "The signed-out host dropped an eligible summary", 15)

    def read_without_model(route, expected):
        chapter = api("GET", route)
        selection = {key: chapter[key] for key in ("task_id", "session_id", "trail_session_id")}
        compact = api("POST", "/v1/history/session-summaries",
                      {"host_id":host, "tasks":[selection | {"reply_excerpt":True}]})
        row, = compact["sessions"]
        assert row["source"] == "indexed_activity" and "pending_turn" not in row, row
        assert row["reply_excerpt"]["summary"] == expected
        verify_reply(api, host, selection, row["reply_excerpt"], expected)
        assert not calls.exists() and not api("GET", path)["used_microfuel"]

    with closing(sqlite3.connect(home / "vapor.db", timeout=5)) as db:
        retired = bind("cancelled", fixture("66", 1))
        report("cancelled", "cancelled")
        old, _ = waiting(db, retired)
        # spec[verify summary.turn.automatic]
        # The earlier session was checked before this signed-out one. More
        # activity must leave one bounded recheck, without spending retries.
        prior = parse_qs(urlsplit(earlier).query)["task_id"][0]
        def recheck():
            row = queued(db, prior)
            now = int(time.time())
            if row and now < row[1] <= now + 20:
                return row
        report("older", "old-working", "working")
        first_seq, due = eventually(recheck, "Repeated activity lost the earlier session's recheck", 5)
        report("older", "old-idle")
        def same_deadline():
            row = recheck()
            return row and row[0] > first_seq and row[1] == due
        eventually(same_deadline, "New activity postponed the earlier session's recheck", 5)
        # Waiting for one session must not monopolize the worker.
        other = bind("neighbour", fixture("77", 1))
        report("neighbour", "neighbour")
        second, _ = waiting(db, other)
        # A duplicate settings save while signed out must keep both pending jobs.
        assert api("POST", path, settings)["since"] == policy["since"]
        assert waiting(db, retired)[0] == old and waiting(db, other)[0] == second
        assert not calls.exists() and not api("GET", path)["used_microfuel"]
        api("POST", path, {"action":"off"})
        assert not db.execute("SELECT 1 FROM automatic_summary_queue WHERE host=? AND task IN (?,?)",
                              (host, old, second)).fetchone()
        read_without_model(retired, "Checked the sample.")
        later = api("POST", path, settings)["since"] + 1
        time.sleep(max(0, later - time.time() + 0.05))

        route = bind("automatic", fixture("22", 3))
        report("automatic", "ready")
        task, seq = waiting(db, route)
        read_without_model(route, "Drafted the news.")
        sign_in()
        assert api("GET", routing)["ready"] == ["claude"], "Review dropped the locally pinned helper"
        # Advance only this retry in the disposable host, without a new session event.
        def retry():
            with db:
                updated = db.execute("UPDATE automatic_summary_queue SET due=0 WHERE host=? AND task=? AND seq=?",
                                     (host, task, seq))
                assert updated.rowcount == 1

        # spec[verify helper.headroom] The folder stayed put but the login
        # or plan changed after /v1/probe. Wait for a fresh meter before paying.
        if not grouped_prompts:
            marker = home / "fixture-switch"
            for switch in (
                {"accountId":"another-seat"}, {"orgId":"another-org"}, {"planTier":"max_5x"},
                # A switch after the two discovery checks, before reservation.
                {"accountId":"late-switch", "after":2},
            ):
                marker.write_text(json.dumps(switch))
                retry()
                def blocked():
                    assert not calls.exists(), "The helper spent against another subscription's meter"
                    return db.execute(
                        "SELECT 1 FROM automatic_summary_queue WHERE host=? AND task=? AND seq=? "
                        "AND attempts=0 AND due>?", (host, task, seq, int(time.time()) + 2)).fetchone()
                eventually(blocked, "The switched login must wait for a fresh meter", 15)
                status = api("GET", path)
                assert not status["used_microfuel"] and not status["reserved_microfuel"]
                assert status["last_issue"] == "capacity"
                marker.unlink()
        retry()

    def generated():
        ready = api("GET", route)
        return ready if (ready.get("latest_turn") or {}).get("summary") == "Drafted the news." else None

    ready = eventually(generated, "No automatic chapter boundary", 60)
    assert eventually(lambda: api("GET", path)["last_generated_at_secs"], "Missing generation time", 10) >= later
    # spec[verify summary.chapter.same-call] spec[verify summary.final.harness-model+2]
    # Read the compact and expanded views before counting calls. Crossing a
    # boundary must publish both chapter edits with the same third reply.
    assert ready["chapters"] == [
        {"first_turn":1, "last_turn":2, "title":"Sample verified", "summary":"The sample passed twice."},
        {"first_turn":3, "last_turn":3, "title":"Release announcement", "summary":"The announcement is ready for editing."},
    ], ready
    expanded = api("GET", route + "&expand=1")
    first = expanded["chapters"][0]
    second = api("GET", route + "&expand=3")["chapters"][1]
    assert [t["summary"] for t in first["turns"]] == ["Checked the sample.", "The second sample passed."]
    assert second["turns"] == [ready["latest_turn"]]
    verify_terminal_summary(api, ready, expanded)
    # spec[verify session.title.generated+2]
    assert ready["chapters"][-1]["title"] == "Release announcement"
    if grid:
        # The private chapter changed. An existing pane keeps its public session name.
        assert ready["chapters"][-1]["title"] != title
        check_pane()
    assert api("GET", path)["used_microfuel"] == 1_350_000
    report("automatic", "duplicate")
    assert calls.read_text().splitlines() == ["1", "2", "3"]

    # An unusable model result must not orphan every subsequent turn.
    # The second turn contradicts its own chapter decision. Keep only its
    # checked summary, with neither proposed chapter and no extra call.
    (home / "missing-title").touch()
    recovery = bind("recovery", fixture("44", 2))
    report("recovery", "malformed")
    def recovered():
        value = api("GET", recovery)
        return (value.get("latest_turn") or {}).get("summary") == "The second sample passed."
    eventually(recovered, "The invalid first turn stranded the second", 45)
    eventually(lambda: api("GET", path)["last_issue"] == "",
               "A generated turn without a new chapter left the earlier error visible", 5)
    assert api("GET", path)["last_generated_at_secs"] >= policy["since"]
    preserved = api("GET", recovery + "&expand=1")["chapters"]
    assert len(preserved) == 1 and preserved[0]["title"] == "Summary unavailable", preserved
    assert preserved[0]["summary"] == "The first turn has no generated summary."
    rows = preserved[0]["turns"]
    assert [t["turn"] for t in rows] == [1, 2] and rows[1]["summary"] == "The second sample passed.", rows
    assert len(rows) == 2 and rows[0]["summary"].startswith("Excerpt · Checked the sample."), rows
    assert calls.read_text().splitlines() == ["1", "2", "3", "1", "2"]
    (home / "missing-title").unlink()

    if not grouped_prompts:
        # The weekly meter has whole-second precision. Charges in the same
        # second as a reading still count against the next helper call.
        # Start the next scenario with a genuinely newer reading, even on
        # machines that completed several synthetic turns in one second.
        with closing(sqlite3.connect(home / "vapor.db", timeout=5)) as db:
            last_charge, = db.execute(
                "SELECT max(at) FROM mission_budget_entries "
                "WHERE budget_id='turn.summarize' AND movement='charge'").fetchone()
        eventually(lambda: int(time.time()) > last_charge, "Meter clock did not advance", 3)
        api("POST", "/v1/probe")

    # Stop the provider after dispatch and revoke. Usage is still measured,
    # but the late answer must never become the title or a generated summary.
    barrier = home / "observe-first-preview"
    barrier.touch()
    late = bind("withdrawn", fixture("33", 1))
    report("withdrawn", "pending")
    eventually(lambda: len(calls.read_text().splitlines()) == 6, "No automatic dispatch", 30)
    assert api("GET", path)["used_microfuel"] == 3_250_000
    assert api("GET", path)["reserved_microfuel"] == 1_000_000
    # The first helper is waiting on the barrier. A repeated event and a
    # second paid turn must leave a different session's local status reachable.
    report("withdrawn", "while-running")
    queued = bind("queued", fixture("67", 1))
    report("queued", "queued")
    local = bind("separate", fixture("68", 1))
    report("separate", "local")
    def local_status():
        value = api("GET", local)
        return (value.get("latest_turn") or {}).get("summary") == "Summary unavailable. Turn exceeds the size limit."
    eventually(local_status, "A slow helper blocked another session's local status", 12)
    assert api("GET", path)["used_microfuel"] == 3_250_000
    assert len(calls.read_text().splitlines()) == 6
    assert not api("POST", path, {"action":"off"})["enabled"]
    barrier.unlink()
    eventually(lambda: api("GET", path)["used_microfuel"] == 2_700_000, "Missing late receipt", 30)
    assert "Sample verification" not in json.dumps(api("GET", late))
    assert "Sample verification" not in json.dumps(api("GET", queued))
    assert calls.read_text().splitlines() == ["1", "2", "3", "1", "2", "1"]
    assert api("GET", route)["chapters"] == ready["chapters"]
    if grid:
        api("POST", "/v1/history/forget", {"session_id":ready["trail_session_id"]})
        check_pane()
        assert len(calls.read_text().splitlines()) == 6
        print("Verified one placement and a stable public pane label across chapter changes and withdrawal.")
    reset = api("POST", path, settings | {"daily_fuel":2})
    assert reset["used_microfuel"] == 2_700_000
    api("POST", path, {"action":"off"})
    # An interrupted native turn occupies a real position. Only the following
    # completed turn reaches the synthetic helper and consumes its allowance.
    catalog = api("GET", path + "/models")
    model = "claude-sonnet-4-6"
    assert catalog == {"host_id":host, "availability":"ready", "models":[{"model":model,"efforts":["low","max"]}]}, catalog
    preview = api("GET", routing)
    assert preview["ready"] == ["claude"] and preview["example"] == {"from":"claude", "to":None}
    assert preview["preferences"] == prefs
    saved = api("GET", path)
    chosen = settings | {"source":"all","daily_fuel":6,"model":model,"effort":"max",
                         "host_id":host,"revision":saved["revision"]}
    for unavailable in [{"model":"claude-opus-4-6"}, {"model":"claude-sonnet-4-5"}, {"effort":"medium"}]:
        api("POST", path, chosen | unavailable, expected_status=409)
    assert api("GET",path) == saved
    (home/"summary-max").touch()
    policy = api("POST", path, chosen)
    assert policy["model"] == model and policy["effort"] == "max"
    assert policy["revision"] == saved["revision"] + 1
    assert api("GET", path) == policy
    start = policy["since"] + 1
    time.sleep(max(0, start - time.time() + 0.05))
    conversation = native[:-2] + "55"
    copy = home / ".codex" / "sessions" / ("rollout-" + conversation + ".jsonl")
    copy.parent.mkdir(parents=True, exist_ok=True)
    stamp = datetime.fromtimestamp(start, timezone.utc).isoformat()
    codex_events = [
        ("session_meta", {"id":conversation}),
        ("turn_context", {"turn_id":"interrupted"}),
        ("event_msg", {"type":"user_message","message":"Private aborted prompt."}),
        ("event_msg", {"type":"turn_aborted","last_agent_message":"Private partial reply."}),
        ("turn_context", {"turn_id":"resumed"}),
        ("event_msg", {"type":"user_message","message":"Review the sample."}),
        ("event_msg", {"type":"task_complete","last_agent_message":"Reviewed the second sample."}),
    ]
    copy.write_text("".join(json.dumps({"timestamp":stamp, "type":kind, "payload":payload})+"\n"
                            for kind, payload in codex_events))
    trail(["sync","--codex",copy])

    # Simulate a short Mission pass. The wrapper reports idle before its
    # single native receipt arrives. No extra activity event follows.
    wrapper = "mission-" + "5"*32
    resumed = bind(wrapper, None, "codex")
    report(wrapper, "after-stop")
    assert api("GET", resumed)["state"] == "unavailable"
    receipt = home / ".local/state/vapor/mission-runs" / wrapper
    receipt.mkdir(mode=0o700, parents=True)
    (receipt / "segment-1").write_text("1")
    (receipt / "source-1").write_text(json.dumps({"harness":"codex", "id":conversation, "path":str(copy)}))
    def resumed_turn():
        value = api("GET", resumed)
        return (value.get("latest_turn") or {}).get("summary") == "The second sample passed."
    eventually(resumed_turn, "An interruption stranded the next completed turn", 45)
    view = api("GET", resumed + "&expand=1")
    rows = view["chapters"][0]["turns"]
    assert view["source"] == "supplied_digests" and "Private" not in json.dumps(view), view
    assert [t["turn"] for t in rows] == [1, 2] and rows[0]["summary"] == "Summary unavailable. Turn interrupted.", rows
    assert calls.read_text().splitlines() == ["1", "2", "3", "1", "2", "1", "2"]
    assert api("GET", path)["used_microfuel"] == 3_150_000
    (receipt / "ambiguous").touch()
    assert api("GET", resumed)["state"] == "unavailable"

    # The default replay exceeds the text limit by one byte. A paired
    # source build can instead exceed the segment limit with short prompts.
    conversation = native[:-2] + "88"
    copy = copy.with_name("rollout-" + conversation + ".jsonl")
    if grouped_prompts:
        prompts = [("event_msg", {"type":"user_message", "id":f"follow-{i}", "message":f"xxxxx{i:04}"})
                   for i in range(grouped_prompts)]
        answer = "Done."
    else:
        prompts = [("event_msg", {"type":"user_message", "message":"Show"})]
        answer = "x"*(64*1024-3)
    large_events = [
        ("session_meta", {"id":conversation}),
        ("turn_context", {"turn_id":"oversized"}),
        *prompts,
        ("event_msg", {"type":"task_complete","last_agent_message":answer}),
        *codex_events[4:],
    ]
    transcript = "".join(json.dumps({"timestamp":stamp, "type":kind, "payload":payload})+"\n"
                         for kind, payload in large_events)
    copy.write_text(transcript)
    trail(["sync","--codex",copy])
    oversized = bind("oversized", conversation, "codex")
    report("oversized", "after-oversize")
    def after_oversize():
        value = api("GET", oversized)
        return (value.get("latest_turn") or {}).get("summary") == "The second sample passed."
    try:
        eventually(after_oversize, "An oversized turn stranded the next completed turn", 45)
    except AssertionError as error:
        status = api("GET", path)
        raise AssertionError(f"{error} (issue={status.get('last_issue')}, "
                             f"calls={len(calls.read_text().splitlines())}, "
                             f"reserved={status['reserved_microfuel']})") from error
    view = api("GET", oversized + "&expand=1")
    rows = view["chapters"][0]["turns"]
    assert view["source"] == "supplied_digests" and "xxxxx" not in json.dumps(view), view
    assert [t["turn"] for t in rows] == [1, 2], rows
    assert rows[0]["summary"] == "Summary unavailable. Turn exceeds the size limit.", rows
    assert calls.read_text().splitlines() == ["1", "2", "3", "1", "2", "1", "2", "2"]
    assert api("GET", path)["used_microfuel"] == 3_600_000
    # Editing the last follow-up or the middle of a long reply invalidates
    # the entire prefix even when the IDs and total byte count stay fixed.
    offset = transcript.index(f"xxxxx{grouped_prompts-1:04}") if grouped_prompts else 30000
    copy.write_text(transcript[:offset] + "y" + transcript[offset+1:])
    assert not after_oversize()
    if grouped_prompts:
        print(f"Verified a local status for {grouped_prompts} prompts, one summary for the next turn and withdrawal on edit.")
    api("POST", path, {"action":"off"})
    brief = {"title":"Panel", "instructions":"Test dashboard", "project":"sample", "cwd":str(home / "src" / "sample"),
             "work_class":"taste", "daily_microfuel":0, "estimate_microfuel":1_000_000,
             "capacity_microfuel":2_000_000, "wake":{"kind":"manual"}}
    api("POST", "/v1/missions/commands", {"host":host, "mission_id":"panel", "request_id":"create-panel",
        "expected_revision":0, "action":{"kind":"create", "brief":brief}})
    verify_panel(api, host, "mission", "panel")
    print("Verified opt-in with the default kernel, pre-consent exclusion, sign-in after the final turn, "
          "automatic chapter updates, repeated settings, duplicate delivery, interruption and oversized turn "
          "recovery, withdrawal and settlement of in-flight usage.")

# spec[verify field.agent.tabs+2]
def verify_panel(api, host, kind, identifier):
    subject = {"host_id":host, "kind":kind, "id":identifier}
    read, write = "/v1/panel/read", "/v1/panel/set"
    first = api("POST", read, subject)
    assert first["revision"] == 0
    if kind == "session":
        assert [tab["app"] for tab in first["tabs"]] == ["forum"]
    else:
        assert not first["tabs"]
    items = [{"app":"forum", "id":"notes", "title":"Test notes", "target":"thread-4"},
             {"app":"music", "id":"listen", "title":"Take 2", "target":"take-2", "pinned":False}]
    second = api("POST", write, first | {"tabs":items, "focus":"notes"})
    assert second["revision"] == 1 and second["tabs"][0]["pinned"]
    assert api("POST", write, first | {"tabs":items, "focus":"notes"}) == second
    api("POST", write, first, expected_status=409)
    api("POST", write, second | {"tabs":[items[0],items[0]]}, expected_status=400)
    api("POST", write, second | {"tabs":[items[0] | {"target":"file:///x"}]}, expected_status=400)
    assert api("POST", read, subject) == second
    third = api("POST", write, second | {"tabs":[items[1],items[0] | {"title":"Latest"}], "focus":"listen"})
    assert [tab["title"] for tab in third["tabs"]] == ["Take 2","Latest"]
    empty = api("POST", write, third | {"tabs":[], "focus":None})
    assert empty["revision"] == 3 and not empty["tabs"] and api("POST", read, subject) == empty
